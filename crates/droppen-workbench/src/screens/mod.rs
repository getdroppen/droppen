//! Persistent screens — saved pane layouts.
//!
//! A screen's layout is a binary split tree whose leaves *reference*
//! server-side resources (sessions, terminals, chats); the server never
//! interprets those ids and never owns what they point at, so deleting a screen
//! leaves the resources alone.
//!
//! A screen belongs to one instance rather than being shared like most sidecars:
//! those leaf ids name terminals and resident sessions that only their own
//! server can resolve, so a layout from a sibling instance is a screen of dead
//! panes ([`droppen_instance::instance`]). The layouts are rows in the instance database;
//! nothing reads or writes `screens.json`.
//!
//! The tree arrives from the web client, which makes the sanitizers below the
//! security boundary rather than a tidying step: nothing from the request is
//! echoed back into the file. Every node the server stores is rebuilt here from
//! values it has just checked, so an unknown pane kind, a hostile id, a
//! thousand-deep tree or a `ratio` of `1e9` cannot survive a round trip.
//!
//! # Where a screen actually lives
//!
//! In [`droppen_instance::db`], one row per layout. A `screens.json` written *in place* —
//! `tokio::fs::write` straight over the live file with no lock of any kind — is
//! truncated by a crash in that window, and a reader that turns a truncated
//! file into an empty list loses every layout at once rather than one. A
//! transaction has no such window; nothing opens `screens.json`.
//!
//! # Two devices, one layout
//!
//! A phone and a laptop open the same screen. Without [`Screen::revision`] the
//! server could not tell their saves apart: a layout save replaces the whole
//! tree, so whoever saved last would erase the other without either of them
//! seeing it.
//!
//! So every row carries a revision, bumped by each write, and a save names the
//! revision it started from: a save based on a revision that is no longer the
//! stored one is refused with `409` and the screen as it is now, so the client
//! adopts it rather than overwriting it. Membership and order carry a revision
//! of their own ([`ScreenList::list_revision`]), and every change to them
//! touches only the rows it is about — a create inserts one, a delete removes
//! one, a reorder moves positions — inside one transaction, so two devices'
//! creates and deletes compose instead of the later one restoring a list
//! without the earlier one's row. After each write the global feed says so
//! (`screens:changed`, `screens:list`), which is how the other device learns it
//! should look again.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::SystemTime;

use gotcha::axum::http::StatusCode;
use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use unicode_segmentation::UnicodeSegmentation;

use droppen_http::refresh::Refresh;
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
use droppen_http::SendResult;
use droppen_http::openapi_ext::{AnyValue, Optional};
use droppen_instance::paths::Paths;
use droppen_base::time::iso8601;

/// How many leaves one layout may hold. A split turns one pending slot into
/// two, so the budget is spent on splits rather than on leaves directly.
const MAX_LEAVES: u32 = 6;
/// How long a screen title may be, in characters.
const MAX_TITLE: usize = 100;
/// Bound an emoji sequence without cutting a joined glyph in half.
const MAX_EMOJI: usize = 32;
/// The smallest share a split may give either side; the ratio is clamped into
/// `[MIN_RATIO, 1 - MIN_RATIO]` so a pane can never be squeezed out of sight.
const MIN_RATIO: f64 = 0.1;
/// The longest id a leaf may carry, in characters.
const MAX_LEAF_ID: usize = 100;
/// The longest resource id a pane's content may reference, in characters.
const MAX_CONTENT_ID: usize = 200;

/// One saved pane layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Screen {
    /// Stable id, a uuid v4.
    pub id: String,
    /// Display name.
    pub title: String,
    /// Custom rail icon; absent uses the default grid icon.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub emoji: Optional<String>,
    /// The sanitized pane tree. Client-owned in shape, which is why the schema
    /// says `any` and why the server rebuilds it rather than storing it.
    pub layout: AnyValue,
    /// When it was created, ISO-8601.
    pub created_at: String,
    /// When it last changed, ISO-8601.
    pub updated_at: String,
    /// Bumped by every successful write to this screen, starting at 1. A
    /// `PATCH` names the revision it was based on and is refused with `409`
    /// when the screen has moved on since.
    pub revision: u64,
}

/// The screen list response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScreenList {
    /// Every saved screen, in order.
    pub screens: Vec<Screen>,
    /// Bumped by every create, delete and reorder, starting at 1. A list
    /// operation may name it as `baseListRevision` to be refused when stale.
    pub list_revision: u64,
}

/// The `409` a `PATCH` gets when the screen changed since its `baseRevision`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
pub struct ScreenConflict {
    /// Always `revision_conflict`.
    pub error: String,
    /// The screen as it is now, for the client to adopt.
    pub screen: Screen,
}

/// The `409` a list operation gets when its `baseListRevision` is stale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScreenListConflict {
    /// Always `list_revision_conflict`.
    pub error: String,
    /// The list as it is now.
    pub screens: Vec<Screen>,
    /// Its current revision.
    pub list_revision: u64,
}

/// The body of `POST /api/screens`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScreenCreate {
    /// Display name; a missing or blank one becomes `screen N`.
    ///
    /// [`Optional`] rather than `Option`: the contract is `z.string().optional()`
    /// without `.nullable()`, and a plain `Option` documents `string | null`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub title: Optional<String>,
    /// The list revision the client last saw; when given and stale, nothing is
    /// created and the answer is `409` with the current list.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub base_list_revision: Optional<u64>,
}

/// The body of `PATCH /api/screens/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScreenUpdate {
    /// The revision this save was made against. It must still be the stored
    /// one; otherwise nothing is written and the answer is `409` with the
    /// screen as it is now.
    pub base_revision: u64,
    /// New display name; absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub title: Optional<String>,
    /// One emoji; blank restores the default icon, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub emoji: Optional<String>,
    /// New pane tree; absent leaves it alone, and an explicit `null` is a
    /// supplied layout, sanitized down to a single empty pane.
    // The custom deserializer is what keeps "absent" and "`null`" apart:
    // [`Optional`] alone folds a JSON `null` into `None`, but the contract
    // treats an explicit `null` as a layout that was *supplied*, sanitized down
    // to a single empty pane.
    #[serde(default, deserialize_with = "explicit_layout", skip_serializing_if = "Optional::is_none")]
    pub layout: Optional<AnyValue>,
}

/// The body of `PUT /api/screens/order`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ScreenOrder {
    /// Screen ids in the order wanted. Ids the server does not have are
    /// ignored, and screens the list does not name keep their relative order
    /// after the ones it does — so a reorder from a device that has not seen a
    /// screen another one just made cannot lose it.
    pub ids: Vec<String>,
    /// The list revision the client last saw; when given and stale, nothing
    /// moves and the answer is `409` with the current list.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub base_list_revision: Optional<u64>,
}

/// Query for `DELETE /api/screens/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Schematic)]
pub struct ScreenDeleteQuery {
    /// The list revision the client last saw; when given and stale, nothing is
    /// deleted and the answer is `409` with the current list.
    #[serde(rename = "baseListRevision")]
    pub base_list_revision: Option<u64>,
}

/// Read a present-but-possibly-null field as `Some`, so the handler can tell it
/// apart from a field that was not sent at all.
fn explicit_layout<'de, D>(deserializer: D) -> Result<Optional<AnyValue>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(|value| Optional(Some(AnyValue(value))))
}

/// A fresh uuid v4, the id every sanitized node falls back to.
fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Now, in the format the transcript timestamps already use.
fn now() -> String {
    iso8601(SystemTime::now())
}

/// The content of a pane showing nothing yet.
#[cfg(test)]
fn picker() -> Value {
    PaneContent::picker().to_value()
}

/// A leaf holding nothing — the shape an unusable node degrades to.
fn picker_leaf() -> Value {
    Node::picker_leaf().to_value()
}

/// One node of a pane tree as the server stores and serves it (a [`Screen`]'s
/// `layout`), every field rebuilt from a value just checked.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Node {
    /// Two panes side by side (`row`) or stacked (`column`), `ratio` the first
    /// one's share.
    Split {
        id: String,
        direction: Direction,
        ratio: f64,
        children: Box<[Node; 2]>,
    },
    /// One pane.
    Leaf { id: String, content: PaneContent },
}

/// How a split lays out its two children.
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Row,
    Column,
}

/// What a leaf shows, tagged `kind`. `machine` is there only on the kinds that
/// are on a device, and only when the client sent one ([`PaneContent::on`]).
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
enum PaneContent {
    Picker {
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Session {
        source: String,
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Chat {
        chat_kind: String,
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Terminal {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    NewSession {
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Tasks,
    /// `state` is the pane's own and opaque to the server: kept as sent, in the
    /// order sent, when [`ScreenContent::plugin_content`] lets it through.
    Plugin {
        plugin: String,
        pane: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<serde_json::Map<String, Value>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Files {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Browser { id: String },
}

impl Node {
    /// A leaf holding nothing.
    fn picker_leaf() -> Self {
        Node::Leaf {
            id: new_id(),
            content: PaneContent::picker(),
        }
    }

    /// See [`ScreenNode::sanitize_node`].
    fn sanitize(raw: Option<&Value>, budget: &mut u32) -> Self {
        let Some(Value::Object(raw)) = raw else { return Self::picker_leaf() };

        let children = raw.get("children").and_then(Value::as_array).filter(|c| c.len() == 2);
        if let Some(children) = children {
            if raw.get("type").and_then(Value::as_str) == Some("split") && *budget >= 2 {
                *budget -= 1;
                let ratio = raw.get("ratio").and_then(Value::as_f64).unwrap_or(0.5).clamp(MIN_RATIO, 1.0 - MIN_RATIO);
                let direction = if raw.get("direction").and_then(Value::as_str) == Some("column") {
                    Direction::Column
                } else {
                    Direction::Row
                };
                return Node::Split {
                    id: raw.get("id").sanitize_id(),
                    direction,
                    ratio,
                    children: Box::new([Self::sanitize(children.first(), budget), Self::sanitize(children.get(1), budget)]),
                };
            }
        }
        Node::Leaf {
            id: raw.get("id").sanitize_id(),
            content: PaneContent::sanitize(raw.get("content")),
        }
    }

    /// As a [`Screen`]'s `layout` holds it.
    fn to_value(&self) -> Value {
        // Strings, clamped ratios and the plugin state, which always encode.
        serde_json::to_value(self).unwrap_or_default()
    }
}

impl PaneContent {
    /// The content of a pane showing nothing yet.
    fn picker() -> Self {
        PaneContent::Picker { machine: None }
    }

    /// The `kind` it is written under.
    fn kind(&self) -> &'static str {
        match self {
            PaneContent::Picker { .. } => "picker",
            PaneContent::Session { .. } => "session",
            PaneContent::Chat { .. } => "chat",
            PaneContent::Terminal { .. } => "terminal",
            PaneContent::NewSession { .. } => "new-session",
            PaneContent::Tasks => "tasks",
            PaneContent::Plugin { .. } => "plugin",
            PaneContent::Files { .. } => "files",
            PaneContent::Browser { .. } => "browser",
        }
    }

    /// On `machine`, for the kinds that are on a device — a session, a chat, a
    /// terminal, a folder, and a picker choosing from one; the others as they are.
    fn on(mut self, machine: &str) -> Self {
        match &mut self {
            PaneContent::Picker { machine: on }
            | PaneContent::Session { machine: on, .. }
            | PaneContent::Chat { machine: on, .. }
            | PaneContent::Terminal { machine: on, .. }
            | PaneContent::NewSession { machine: on }
            | PaneContent::Plugin { machine: on, .. }
            | PaneContent::Files { machine: on, .. } => *on = Some(machine.to_owned()),
            PaneContent::Tasks | PaneContent::Browser { .. } => {}
        }
        self
    }

    /// What a leaf shows: [`PaneContent::sanitize_kind`], with the device it is
    /// on ([`ScreenContent::content_machine`]) kept on the kinds that are on
    /// one — a session, a chat, a terminal, a folder, and a picker choosing
    /// from one.
    fn sanitize(raw: Option<&Value>) -> Self {
        let content = Self::sanitize_kind(raw);
        if let Some(Value::Object(raw)) = raw {
            // Only on the kind that was sent: content that degraded (to a picker) is nobody's.
            if raw.get("kind").and_then(Value::as_str) == Some(content.kind()) {
                if let Some(machine) = raw.content_machine() {
                    return content.on(machine);
                }
            }
        }
        content
    }

    /// What a leaf shows, without the device it is on.
    ///
    /// Anything the server does not recognise — a newer client's pane kind, a
    /// corrupt file, a leaf whose id went missing — degrades to an empty slot
    /// the user can refill, which is always safe because the referenced
    /// resource is never touched either way.
    fn sanitize_kind(raw: Option<&Value>) -> Self {
        let Some(Value::Object(raw)) = raw else { return Self::picker() };
        let id = raw.content_id().map(str::to_owned);
        match raw.get("kind").and_then(Value::as_str) {
            Some("session") => match (id, raw.get("source").and_then(Value::as_str)) {
                (Some(id), Some(source @ ("claude" | "codex"))) => PaneContent::Session {
                    source: source.to_owned(),
                    id,
                    machine: None,
                },
                _ => Self::picker(),
            },
            Some("chat") => match (id, raw.get("chatKind").and_then(Value::as_str)) {
                (Some(id), Some(kind @ ("claude" | "codex" | "api"))) => PaneContent::Chat {
                    chat_kind: kind.to_owned(),
                    id,
                    machine: None,
                },
                _ => Self::picker(),
            },
            Some("terminal") => id.map_or_else(Self::picker, |id| PaneContent::Terminal { id, machine: None }),
            // The empty session view a session is started from: nothing of its own
            // to check, and it names no resource — it becomes a `session` pane
            // once its first message has started one.
            Some("new-session") => PaneContent::NewSession { machine: None },
            // The built-in task checklist. Kept for ever: a layout saved by an
            // older build still holds it, and the web reads it as the `tasks`
            // plugin's `checklist` pane.
            Some("tasks") => PaneContent::Tasks,
            // A plugin's pane. Kept whether or not that plugin is on — or even
            // bundled — for the reason `browser` below is: the server does not own
            // these ids, and degrading one would rewrite the user's layout on the
            // next save, so turning a plugin back on would not bring its pane back.
            Some("plugin") => raw.plugin_content().unwrap_or_else(Self::picker),
            Some("files") => {
                // Locations only; file API containment and authorization still
                // apply when the pane actually requests a directory or file.
                let location = |key: &str| {
                    raw.get(key)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
                        .map(str::to_owned)
                };
                PaneContent::Files {
                    path: location("path"),
                    file: location("file"),
                    machine: None,
                }
            }
            // No route serves a browser pane, but a row written by an older build
            // still holds one and the web still renders it as a picker. Degrading it
            // here would silently rewrite the user's layout on the next save; the
            // server does not own these ids and must not.
            Some("browser") => id.map_or_else(Self::picker, |id| PaneContent::Browser { id }),
            _ => Self::picker(),
        }
    }

    /// As a leaf's `content` holds it.
    #[cfg(test)]
    fn to_value(&self) -> Value {
        // Checked strings and the plugin state, which always encode.
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// Reading a stored screen's JSON.
trait ScreenJson {
    /// One screen, rebuilt field by field from whatever payload the store
    /// handed back.
    ///
    /// The same coercion on both sides of the database, and deliberately so: a
    /// `payload` column holds the JSON a [`Screen`] serialises to, so a row
    /// written by a build that has since changed costs the field it broke
    /// rather than the screen.
    fn screen_at(&self, index: usize) -> Screen;

    /// [`ScreenJson::screen_at`] for a row, with the revision its column holds.
    ///
    /// The column rather than the copy inside `payload`, because the `.prev`
    /// binary rewrites rows naming only `id, ordinal, payload` — its rows land
    /// at the column's default and a stale `revision` left in their JSON must
    /// not outrank that.
    fn screen_in_row(&self, index: usize, revision: i64) -> Screen;
}

impl ScreenJson for Value {
    fn screen_at(&self, index: usize) -> Screen {
        Screen {
            id: self.get("id").sanitize_id(),
            title: sanitize_title(self.get("title").and_then(Value::as_str), &format!("screen {}", index + 1)),
            emoji: self
                .get("emoji")
                .and_then(Value::as_str)
                .and_then(|value| parse_emoji(value).ok().flatten())
                .into(),
            layout: AnyValue(self.get("layout").sanitize_layout()),
            created_at: self.get("createdAt").and_then(Value::as_str).map_or_else(now, str::to_owned),
            updated_at: self.get("updatedAt").and_then(Value::as_str).map_or_else(now, str::to_owned),
            // The `revision` column is the truth for a row; see
            // [`ScreenJson::screen_in_row`]. This is where every screen starts,
            // and a row overrides it.
            revision: 1,
        }
    }

    fn screen_in_row(&self, index: usize, revision: i64) -> Screen {
        Screen {
            revision: u64::try_from(revision).unwrap_or(1).max(1),
            ..self.screen_at(index)
        }
    }
}

/// Rebuilding one node of a pane tree from checked values.
pub trait ScreenNode {
    /// An id the client supplied, or a fresh one.
    ///
    /// A blank id is as unusable as a missing one: it names nothing.
    fn sanitize_id(&self) -> String;

    /// A whole pane tree, rebuilt within one leaf budget.
    fn sanitize_layout(&self) -> Value;

    /// One node of the pane tree, rebuilt from checked values.
    ///
    /// `budget` is what bounds the recursion: a split costs one slot and yields
    /// two children, so a tree with [`MAX_LEAVES`] slots can nest at most that
    /// many splits no matter how deep the client's own tree goes. Once the
    /// budget is spent the node collapses to a leaf and the remaining subtree
    /// is dropped.
    fn sanitize_node(&self, budget: &mut u32) -> Value;
}

impl ScreenNode for Option<&Value> {
    fn sanitize_id(&self) -> String {
        self.and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.chars().count() <= MAX_LEAF_ID)
            .map(str::to_owned)
            .unwrap_or_else(new_id)
    }

    fn sanitize_layout(&self) -> Value {
        let mut budget = MAX_LEAVES;
        self.sanitize_node(&mut budget)
    }

    fn sanitize_node(&self, budget: &mut u32) -> Value {
        Node::sanitize(*self, budget).to_value()
    }
}

/// Reading one pane's content object.
trait ScreenContent {
    /// The resource id a pane's content references, if it is usable.
    fn content_id(&self) -> Option<&str>;

    /// Which device a pane's content is on, when it is not the device that keeps
    /// the screen (`docs/local-aggregator.md` §6.5): a page holding several
    /// devices — droppen.app — puts a session of one beside a terminal of
    /// another. The server never resolves it (the web does, among the devices it
    /// holds), so it is kept like an id: a non-empty string of at most
    /// [`MAX_CONTENT_ID`] characters with no control or format characters. Absent, or
    /// unusable, the content is this device's.
    fn content_machine(&self) -> Option<&str>;

    /// `{kind: "plugin", plugin, pane, state?}`, rebuilt from checked values: the
    /// plugin a plugin id, the pane `^[a-z][a-z0-9-]{0,31}$`, and the state — the
    /// pane's own, opaque to the server — only when it is a flat object of strings,
    /// numbers, booleans and nulls of at most [`PLUGIN_PANE_STATE_BYTES`] as JSON.
    /// A state that is not is dropped, and the pane kept.
    fn plugin_content(&self) -> Option<PaneContent>;
}

impl ScreenContent for serde_json::Map<String, Value> {
    fn content_id(&self) -> Option<&str> {
        self.get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.chars().count() <= MAX_CONTENT_ID)
    }

    fn content_machine(&self) -> Option<&str> {
        self.get("machine").and_then(Value::as_str).filter(|machine| {
            !machine.is_empty() && machine.chars().count() <= MAX_CONTENT_ID && !machine.chars().any(|c| c.is_control() || is_format(c))
        })
    }

    fn plugin_content(&self) -> Option<PaneContent> {
        let plugin = self.get("plugin").and_then(Value::as_str).filter(|id| droppen_plugin_sdk::valid_id(id))?;
        let pane = self.get("pane").and_then(Value::as_str).filter(|pane| {
            let bytes = pane.as_bytes();
            (1..=32).contains(&bytes.len())
                && bytes[0].is_ascii_lowercase()
                && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        })?;
        let state = match self.get("state") {
            Some(Value::Object(state)) => {
                let flat = state
                    .values()
                    .all(|value| matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null));
                let small = serde_json::to_string(state).is_ok_and(|text| text.len() <= PLUGIN_PANE_STATE_BYTES);
                (flat && small).then(|| state.clone())
            }
            _ => None,
        };
        Some(PaneContent::Plugin {
            plugin: plugin.to_owned(),
            pane: pane.to_owned(),
            state,
            machine: None,
        })
    }
}

/// Unicode's format characters (category Cf): the bidirectional controls,
/// the zero-width ones and the like, which draw nothing and can make one
/// string look like another. Never part of a device id.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}


/// The most a plugin pane's `state` may weigh, as JSON.
const PLUGIN_PANE_STATE_BYTES: usize = 2048;

/// What the sanitizers store, byte for byte: the `payload` column holds it and
/// builds of other versions read it back.
#[cfg(test)]
mod stored_bytes {
    use super::*;

    fn bytes(layout: &Value) -> String {
        serde_json::to_string(&(Some(layout)).sanitize_layout()).unwrap()
    }

    fn leaf(id: &str, content: Value) -> Value {
        json!({ "type": "leaf", "id": id, "content": content, "extra": 1 })
    }

    fn split(id: &str, direction: &str, ratio: Value, a: Value, b: Value) -> Value {
        json!({ "type": "split", "id": id, "direction": direction, "ratio": ratio, "children": [a, b], "extra": 1 })
    }

    /// Five splits (the most the budget allows), ratios clamped, a direction
    /// that is not `column` read as `row`, and the kinds that keep their device.
    #[test]
    fn a_full_tree_with_the_kinds_on_a_device() {
        let m = "d-7f3a";
        let layout = split(
            "s1",
            "row",
            json!(0.3),
            split(
                "s2",
                "column",
                json!(2),
                leaf("l1", json!({ "kind": "session", "source": "claude", "id": "sess-1", "machine": m, "x": 1 })),
                leaf("l2", json!({ "kind": "chat", "chatKind": "api", "id": "chat-1", "machine": m })),
            ),
            split(
                "s3",
                "diagonal",
                Value::Null,
                leaf("l3", json!({ "kind": "terminal", "id": "term-1", "machine": m })),
                split(
                    "s4",
                    "column",
                    json!(0.05),
                    leaf("l4", json!({ "kind": "new-session", "machine": m })),
                    split(
                        "s5",
                        "row",
                        json!(0.5),
                        leaf("l5", json!({ "kind": "files", "path": "/w/a b", "file": "/w/a b/c.png", "machine": m })),
                        leaf("l6", json!({ "kind": "picker", "machine": m })),
                    ),
                ),
            ),
        );
        assert_eq!(
            bytes(&layout),
            concat!(
                r#"{"type":"split","id":"s1","direction":"row","ratio":0.3,"children":[{"type":"split","id":"s2","direction":"column","ratio":0.9,"children":[{"type":"leaf","id":"l1","content":{"kind":"session","source":"claude","id":"sess-1","machine":"d-7f3a"}},"#,
                r#"{"type":"leaf","id":"l2","content":{"kind":"chat","chatKind":"api","id":"chat-1","machine":"d-7f3a"}}]},"#,
                r#"{"type":"split","id":"s3","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l3","content":{"kind":"terminal","id":"term-1","machine":"d-7f3a"}},"#,
                r#"{"type":"split","id":"s4","direction":"column","ratio":0.1,"children":[{"type":"leaf","id":"l4","content":{"kind":"new-session","machine":"d-7f3a"}},"#,
                r#"{"type":"split","id":"s5","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l5","content":{"kind":"files","path":"/w/a b","file":"/w/a b/c.png","machine":"d-7f3a"}},"#,
                r#"{"type":"leaf","id":"l6","content":{"kind":"picker","machine":"d-7f3a"}}]}]}]}]}"#,
            )
        );
    }

    /// The kinds that are on no device (their `machine` goes), a plugin
    /// pane's state in the order it was sent, and content that degrades.
    #[test]
    fn a_tree_with_the_other_kinds_and_degraded_content() {
        let m = "d-7f3a";
        let layout = split(
            "s1",
            "column",
            json!(0.25),
            split(
                "s2",
                "row",
                json!(0.5),
                leaf("l1", json!({ "kind": "tasks", "machine": m })),
                leaf("l2", json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist", "machine": m,
                                  "state": { "zeta": 1, "alpha": "a", "on": true, "none": null } })),
            ),
            split(
                "s3",
                "row",
                json!(0.5),
                leaf("l3", json!({ "kind": "browser", "id": "b-1", "machine": m })),
                split(
                    "s4",
                    "row",
                    json!(0.5),
                    leaf("l4", json!({ "kind": "gopher", "id": "x", "machine": m })),
                    split(
                        "s5",
                        "row",
                        json!(0.5),
                        leaf("l5", json!({ "kind": "session", "source": "nope", "id": "s", "machine": m })),
                        leaf("l6", json!("not an object")),
                    ),
                ),
            ),
        );
        assert_eq!(
            bytes(&layout),
            concat!(
                r#"{"type":"split","id":"s1","direction":"column","ratio":0.25,"children":[{"type":"split","id":"s2","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l1","content":{"kind":"tasks"}},"#,
                r#"{"type":"leaf","id":"l2","content":{"kind":"plugin","plugin":"tasks","pane":"checklist","state":{"zeta":1,"alpha":"a","on":true,"none":null},"machine":"d-7f3a"}}]},"#,
                r#"{"type":"split","id":"s3","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l3","content":{"kind":"browser","id":"b-1"}},"#,
                r#"{"type":"split","id":"s4","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l4","content":{"kind":"picker"}},"#,
                r#"{"type":"split","id":"s5","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l5","content":{"kind":"picker"}},"#,
                r#"{"type":"leaf","id":"l6","content":{"kind":"picker"}}]}]}]}]}"#,
            )
        );
    }

    /// A split past the budget collapses into a leaf under its own id.
    #[test]
    fn a_split_past_the_budget_becomes_a_leaf() {
        let t = |id: &str| leaf(id, json!({ "kind": "terminal", "id": id }));
        let deep = split("s6", "row", json!(0.5), t("l6"), t("l7"));
        let layout = split(
            "s1",
            "row",
            json!(0.5),
            t("l1"),
            split("s2", "row", json!(0.5), t("l2"), split("s3", "row", json!(0.5), t("l3"), split("s4", "row", json!(0.5), t("l4"), split("s5", "row", json!(0.5), t("l5"), deep)))),
        );
        assert_eq!(
            bytes(&layout),
            concat!(
                r#"{"type":"split","id":"s1","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l1","content":{"kind":"terminal","id":"l1"}},"#,
                r#"{"type":"split","id":"s2","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l2","content":{"kind":"terminal","id":"l2"}},"#,
                r#"{"type":"split","id":"s3","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l3","content":{"kind":"terminal","id":"l3"}},"#,
                r#"{"type":"split","id":"s4","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l4","content":{"kind":"terminal","id":"l4"}},"#,
                r#"{"type":"split","id":"s5","direction":"row","ratio":0.5,"children":[{"type":"leaf","id":"l5","content":{"kind":"terminal","id":"l5"}},"#,
                r#"{"type":"leaf","id":"s6","content":{"kind":"picker"}}]}]}]}]}]}"#,
            )
        );
    }

    /// A stored row read back: what the next save writes into `payload`.
    #[test]
    fn a_screen_read_back_is_written_the_same() {
        let row = json!({
            "id": "screen-1", "title": "  Work  ", "emoji": "🧪", "createdAt": "2026-10-01T00:00:00.000Z",
            "updatedAt": "2026-10-02T00:00:00.000Z", "revision": 9, "extra": true,
            "layout": leaf("l1", json!({ "kind": "terminal", "id": "term-1", "machine": "d-1" })),
        });
        assert_eq!(
            row.screen_in_row(0, 4).payload(),
            r#"{"id":"screen-1","title":"Work","emoji":"🧪","layout":{"type":"leaf","id":"l1","content":{"kind":"terminal","id":"term-1","machine":"d-1"}},"createdAt":"2026-10-01T00:00:00.000Z","updatedAt":"2026-10-02T00:00:00.000Z","revision":4}"#
        );
    }

    struct Frames(std::sync::Mutex<Vec<String>>);

    impl droppen_http::refresh::RefreshSink for Frames {
        fn request_refresh(&self, _: Option<(&dyn std::fmt::Display, &str)>) {}
        fn publish(&self, frame: String) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push(frame);
        }
    }

    /// The feed frames that tell other devices to look again.
    #[test]
    fn the_screens_frames() {
        let frames = Arc::new(Frames(std::sync::Mutex::new(Vec::new())));
        let feed = Refresh::new(frames.clone());
        feed.announce_changed("screen-1", 3, false);
        feed.announce_changed("screen-1", 4, true);
        feed.announce_list(7);
        assert_eq!(
            *frames.0.lock().unwrap_or_else(|e| e.into_inner()),
            [
                r#"{"type":"screens:changed","id":"screen-1","revision":3}"#,
                r#"{"type":"screens:changed","id":"screen-1","revision":4,"deleted":true}"#,
                r#"{"type":"screens:list","listRevision":7}"#,
            ]
        );
    }
}

#[cfg(test)]
mod plugin_pane_tests {
    use super::*;

    #[test]
    fn a_plugin_pane_keeps_its_ids_and_a_small_flat_state() {
        let content = json!({
            "kind": "plugin", "plugin": "tasks", "pane": "checklist",
            "state": { "group": "inbox", "limit": 20, "done": false, "since": null },
        });
        assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), content);
        let mut extra = content.clone();
        extra["unknown"] = json!("dropped");
        assert_eq!(PaneContent::sanitize(Some(&extra)).to_value(), content, "unknown fields go, the pane stays");
        let mut on_other = content.clone();
        on_other["machine"] = json!("elsewhere");
        assert_eq!(PaneContent::sanitize(Some(&on_other)).to_value(), on_other, "plugin panes keep their device");
        let bare = json!({ "kind": "plugin", "plugin": "tasks", "pane": "c" });
        assert_eq!(PaneContent::sanitize(Some(&bare)).to_value(), bare);
        let layout = json!({ "type": "leaf", "id": "plugin-1", "content": content });
        assert_eq!((Some(&layout)).sanitize_node(&mut 6), layout);
    }

    #[test]
    fn a_state_that_is_nested_or_too_big_is_dropped_and_the_pane_kept() {
        let bare = json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist" });
        for state in [
            json!({ "nested": { "a": 1 } }),
            json!({ "list": [1, 2] }),
            json!("not an object"),
            json!({ "big": "x".repeat(PLUGIN_PANE_STATE_BYTES) }),
        ] {
            let mut content = bare.clone();
            content["state"] = state;
            assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), bare);
        }
        let mut fits = bare.clone();
        fits["state"] = json!({ "s": "x".repeat(PLUGIN_PANE_STATE_BYTES - 8) });
        assert_eq!(serde_json::to_string(&fits["state"]).unwrap().len(), PLUGIN_PANE_STATE_BYTES);
        assert_eq!(PaneContent::sanitize(Some(&fits)).to_value(), fits, "exactly the limit is within it");
    }

    #[test]
    fn a_plugin_pane_with_bad_ids_is_an_empty_slot() {
        for (plugin, pane) in [
            (json!("Tasks"), json!("checklist")),
            (json!("../x"), json!("checklist")),
            (json!(null), json!("checklist")),
            (json!("tasks"), json!("Checklist")),
            (json!("tasks"), json!("1pane")),
            (json!("tasks"), json!("")),
            (json!("tasks"), json!("x".repeat(33))),
            (json!("tasks"), json!(7)),
        ] {
            let content = json!({ "kind": "plugin", "plugin": plugin, "pane": pane });
            assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), picker(), "{content}");
        }
    }

    #[test]
    fn the_legacy_tasks_pane_is_kept_for_ever() {
        assert_eq!(PaneContent::sanitize(Some(&json!({ "kind": "tasks" }))).to_value(), json!({ "kind": "tasks" }));
    }
}

#[cfg(test)]
mod file_pane_tests {
    use super::*;

    #[test]
    fn file_locations_survive_layout_sanitization_without_unrelated_fields() {
        let content = json!({ "kind": "files", "path": "/home/me/my files", "file": "/home/me/my files/a.png" });
        assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), content);
        let mut input = content.clone();
        input["extra"] = json!("discard");
        assert_eq!(PaneContent::sanitize(Some(&input)).to_value(), content);
        let layout = json!({ "type": "leaf", "id": "files-1", "content": content });
        assert_eq!((Some(&layout)).sanitize_node(&mut 6), layout);
    }

    #[test]
    fn a_pane_keeps_the_device_it_is_on() {
        for content in [
            json!({ "kind": "session", "source": "claude", "id": "s1", "machine": "d-7f3a" }),
            json!({ "kind": "chat", "chatKind": "codex", "id": "c1", "machine": "d-7f3a" }),
            json!({ "kind": "terminal", "id": "t1", "machine": "m-old-style" }),
            json!({ "kind": "files", "path": "/srv", "machine": "d-7f3a" }),
            json!({ "kind": "picker", "machine": "d-7f3a" }),
            json!({ "kind": "new-session", "machine": "d-7f3a" }),
            json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist", "machine": "d-7f3a" }),
        ] {
            assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), content, "{content}");
            let layout = json!({ "type": "leaf", "id": "p", "content": content });
            assert_eq!((Some(&layout)).sanitize_layout(), layout);
        }
        // Absent — every layout from before, and a page with one device — stays absent.
        let plain = json!({ "kind": "session", "source": "claude", "id": "s1" });
        assert_eq!(PaneContent::sanitize(Some(&plain)).to_value(), plain);
        let starting = json!({ "kind": "new-session" });
        assert_eq!(PaneContent::sanitize(Some(&starting)).to_value(), starting, "a session being started stays one");
        let mut extra = starting.clone();
        extra["id"] = json!("s1");
        assert_eq!(PaneContent::sanitize(Some(&extra)).to_value(), starting, "and carries nothing else");
    }

    #[test]
    fn an_unusable_device_is_dropped_and_the_pane_kept() {
        let plain = json!({ "kind": "terminal", "id": "t1" });
        for machine in [
            Value::Null,
            json!(7),
            json!(""),
            json!("a\u{0}b"),
            json!("line\nbreak"),
            json!("d-\u{202E}evil"),
            json!("d-\u{200B}7f3a"),
            json!("\u{FEFF}d-7f3a"),
            json!("d-7f3a\u{2066}"),
            json!("d".repeat(201)),
            json!({ "id": "d-1" }),
        ] {
            let mut content = plain.clone();
            content["machine"] = machine.clone();
            assert_eq!(PaneContent::sanitize(Some(&content)).to_value(), plain, "{machine}");
        }
        // Kinds that are on no device of their own never carry one.
        let tasks = PaneContent::sanitize(Some(&json!({ "kind": "tasks", "machine": "d-7f3a" }))).to_value();
        assert_eq!(tasks, json!({ "kind": "tasks" }));
        // A plugin pane with an unusable device drops the device and keeps the pane.
        let plugin = PaneContent::sanitize(Some(
            &json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist", "machine": "bad\nline" }),
        ))
        .to_value();
        assert_eq!(plugin, json!({ "kind": "plugin", "plugin": "tasks", "pane": "checklist" }));
        // A session that degrades to a picker does not take its device along.
        let broken = PaneContent::sanitize(Some(&json!({ "kind": "session", "source": "nope", "id": "s1", "machine": "d-7f3a" }))).to_value();
        assert_eq!(broken, picker());
    }

    #[test]
    fn malformed_optional_locations_do_not_break_the_file_browser() {
        for path in [Value::Null, json!(123), json!(""), json!("bad\0path"), json!("a".repeat(4097))] {
            assert_eq!(
                PaneContent::sanitize(Some(&json!({ "kind": "files", "path": path, "file": [] }))).to_value(),
                json!({ "kind": "files" })
            );
        }
        assert_eq!(
            PaneContent::sanitize(Some(&json!({ "kind": "files", "path": "~" }))).to_value(),
            json!({ "kind": "files", "path": "~" })
        );
    }
}

/// A trimmed, length-capped title, or `fallback` when nothing usable was given.
fn sanitize_title(value: Option<&str>, fallback: &str) -> String {
    let Some(value) = value else { return fallback.to_string() };
    let title: String = value.trim().chars().take(MAX_TITLE).collect();
    if title.is_empty() {
        fallback.to_string()
    } else {
        title
    }
}

/// Match the web's single-grapheme check, keeping skin tones, flags, keycaps
/// and ZWJ sequences intact. Blank means reset, not an invalid icon.
fn parse_emoji(value: &str) -> Result<Option<String>, &'static str> {
    static EMOJI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\p{Extended_Pictographic}|\A\p{Regional_Indicator}{2}\z|\A[#*0-9]\x{FE0F}?\x{20E3}\z").expect("valid emoji regex")
    });
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().count() > MAX_EMOJI || value.graphemes(true).count() != 1 || !EMOJI.is_match(value) {
        return Err("enter a single emoji");
    }
    Ok(Some(value.to_string()))
}

impl Screen {
    /// This screen as the `payload` column holds it.
    ///
    /// Infallible in practice — a [`Screen`] contains strings and a `Value` —
    /// and the fallback is an empty object rather than a panic because a screen
    /// that somehow will not encode should cost itself and not the save.
    fn payload(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Where the list revision lives, inside [`droppen_instance::db::scope::SCREENS`].
const LIST_REVISION: &str = "list-revision";

/// Reading screens and the list revision.
trait ScreenReads {
    /// Every saved screen, in order.
    ///
    /// A row that will not parse is dropped rather than fatal and an empty
    /// store reads as an empty list: nothing here may lock the user out of
    /// making new screens. `ordinal` is the list's order: a create appends at
    /// the end and [`ScreenStore::reorder`] rewrites it; `rowid` breaks the
    /// tie two rows written by an older build could share.
    fn screens_in(&self) -> rusqlite::Result<Vec<Screen>>;

    /// The list's revision. A store that has never been bumped is at 1, like a
    /// screen nobody has edited.
    fn list_revision_in(&self) -> rusqlite::Result<u64>;

    /// The whole list and its revision, read together.
    fn list_in(&self) -> rusqlite::Result<ScreenList>;

    /// [`Refused::StaleList`] when `base` is not the stored list revision;
    /// `None` when it is, or when no base was named.
    fn stale_list(&self, base: Option<u64>) -> rusqlite::Result<Option<Refused>>;
}

impl ScreenReads for Connection {
    fn screens_in(&self) -> rusqlite::Result<Vec<Screen>> {
        let mut statement = self.prepare("SELECT payload, revision FROM screens ORDER BY ordinal, rowid")?;
        let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
        Ok(rows
            .filter_map(Result::ok)
            .filter_map(|(payload, revision)| serde_json::from_str::<Value>(&payload).ok().map(|entry| (entry, revision)))
            .enumerate()
            .map(|(index, (entry, revision))| (&entry).screen_in_row(index, revision))
            .collect())
    }

    fn list_revision_in(&self) -> rusqlite::Result<u64> {
        let value: Option<String> = self
            .query_row(
                "SELECT value FROM kv WHERE scope = ?1 AND key = ?2",
                (droppen_instance::db::scope::SCREENS, LIST_REVISION),
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.and_then(|value| value.parse().ok()).unwrap_or(1).max(1))
    }

    fn list_in(&self) -> rusqlite::Result<ScreenList> {
        Ok(ScreenList {
            screens: self.screens_in()?,
            list_revision: self.list_revision_in()?,
        })
    }

    fn stale_list(&self, base: Option<u64>) -> rusqlite::Result<Option<Refused>> {
        let Some(base) = base else { return Ok(None) };
        if self.list_revision_in()? == base {
            return Ok(None);
        }
        Ok(Some(Refused::StaleList(self.list_in()?)))
    }
}

/// Moving the list revision on, inside the write that changed the list.
trait ScreenWrite {
    /// Move the list revision on by one.
    fn bump_list_revision(&self) -> rusqlite::Result<u64>;
}

impl ScreenWrite for Transaction<'_> {
    fn bump_list_revision(&self) -> rusqlite::Result<u64> {
        let next = self.list_revision_in()? + 1;
        self.execute(
            "INSERT OR REPLACE INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
            (droppen_instance::db::scope::SCREENS, LIST_REVISION, next.to_string()),
        )?;
        Ok(next)
    }
}

/// The saved screens: rows in the instance's state database
/// ([`Paths::instance_db`]).
///
/// Its own type rather than methods on [`Paths`], so that every read and
/// write of a screen goes through this module.
#[derive(Debug, Clone)]
pub struct ScreenStore(PathBuf);

impl ScreenStore {
    /// The screens of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.instance_db())
    }
}

impl ScreenStore {
    /// Every saved screen, in order.
    pub async fn read(&self) -> Vec<Screen> {
        self.read_list().await.screens
    }
    /// Every saved screen and the list's revision, from one read.
    pub async fn read_list(&self) -> ScreenList {
        let db = droppen_instance::db::at(&self.0);
        db.read(|conn| conn.list_in()).unwrap_or(ScreenList {
            screens: vec![],
            list_revision: 1,
        })
    }
    /// Create a screen holding one empty pane: one row inserted, nothing else
    /// rewritten.
    async fn create(&self, feed: &Refresh, body: ScreenCreate) -> Result<Screen, ApiError> {
        let db = droppen_instance::db::at(&self.0);
        let (screen, list_revision) = db
            .write(|tx| {
                if let Some(stale) = tx.stale_list(body.base_list_revision.0)? {
                    return Ok(Err(stale));
                }
                // Counted and placed inside the transaction, so two creates at once
                // get two different positions rather than one each of the same.
                let (count, ordinal): (i64, i64) = tx.query_row("SELECT count(*), coalesce(max(ordinal) + 1, 0) FROM screens", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
                let stamp = now();
                let screen = Screen {
                    id: new_id(),
                    title: sanitize_title(body.title.as_deref(), &format!("screen {}", count + 1)),
                    emoji: Optional(None),
                    layout: AnyValue(picker_leaf()),
                    created_at: stamp.clone(),
                    updated_at: stamp,
                    revision: 1,
                };
                tx.execute(
                    "INSERT INTO screens (id, ordinal, payload, revision) VALUES (?1, ?2, ?3, 1)",
                    (&screen.id, ordinal, screen.payload()),
                )?;
                Ok(Ok((screen, tx.bump_list_revision()?)))
            })
            .map_err(write_failed)??;
        feed.announce_changed(&screen.id, screen.revision, false);
        feed.announce_list(list_revision);
        Ok(screen)
    }
    /// Patch one screen, if the client's `baseRevision` is still its revision.
    async fn update(&self, feed: &Refresh, id: &str, body: ScreenUpdate) -> Result<Screen, ApiError> {
        let emoji = body.emoji.as_deref().map(parse_emoji).transpose().map_err(ApiError::bad_request)?;
        let db = droppen_instance::db::at(&self.0);
        // A layout autosave and an icon change can arrive together. Read and patch
        // this row in one transaction so neither rewrites the other's old value —
        // and refuse either one that was made against a revision since replaced.
        let next = db
            .write(|tx| {
                let row = tx
                    .query_row("SELECT ordinal, payload, revision FROM screens WHERE id = ?1", [id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
                    })
                    .optional()?;
                let Some((ordinal, stored, revision)) = row else {
                    return Ok(Err(Refused::Missing));
                };
                let Ok(raw) = serde_json::from_str::<Value>(&stored) else {
                    return Ok(Err(Refused::Missing));
                };
                let current = (&raw).screen_in_row(usize::try_from(ordinal).unwrap_or(0), revision);
                if current.revision != body.base_revision {
                    return Ok(Err(Refused::Stale(Box::new(current))));
                }
                let mut next = current;
                if let Some(title) = body.title.as_deref() {
                    next.title = sanitize_title(Some(title), &next.title);
                }
                if let Some(emoji) = emoji {
                    next.emoji = emoji.into();
                }
                if let Some(layout) = body.layout.as_ref() {
                    next.layout = AnyValue((Some(&layout.0)).sanitize_layout());
                }
                next.updated_at = now();
                next.revision += 1;
                tx.execute(
                    "UPDATE screens SET payload = ?1, revision = ?2 WHERE id = ?3",
                    (next.payload(), next.revision as i64, id),
                )?;
                Ok(Ok(next))
            })
            .map_err(write_failed)??;
        feed.announce_changed(&next.id, next.revision, false);
        Ok(next)
    }
    /// Delete one screen: one row removed, nothing else rewritten.
    async fn delete(&self, feed: &Refresh, id: &str, base_list_revision: Option<u64>) -> Result<(), ApiError> {
        let db = droppen_instance::db::at(&self.0);
        let (revision, list_revision) = db
            .write(|tx| {
                if let Some(stale) = tx.stale_list(base_list_revision)? {
                    return Ok(Err(stale));
                }
                let revision: Option<i64> = tx
                    .query_row("SELECT revision FROM screens WHERE id = ?1", [id], |row| row.get(0))
                    .optional()?;
                let Some(revision) = revision else { return Ok(Err(Refused::Missing)) };
                tx.execute("DELETE FROM screens WHERE id = ?1", [id])?;
                // The deletion is the screen's last write, and is numbered as one.
                Ok(Ok((u64::try_from(revision).unwrap_or(1) + 1, tx.bump_list_revision()?)))
            })
            .map_err(write_failed)??;
        feed.announce_changed(id, revision, true);
        feed.announce_list(list_revision);
        Ok(())
    }
    /// Move screens' positions, in one transaction, without touching any payload.
    async fn reorder(&self, feed: &Refresh, body: ScreenOrder) -> Result<ScreenList, ApiError> {
        let db = droppen_instance::db::at(&self.0);
        let (list, moved) = db
            .write(|tx| {
                if let Some(stale) = tx.stale_list(body.base_list_revision.0)? {
                    return Ok(Err(stale));
                }
                let existing: Vec<String> = {
                    let mut statement = tx.prepare("SELECT id FROM screens ORDER BY ordinal, rowid")?;
                    let ids = statement.query_map([], |row| row.get::<_, String>(0))?;
                    ids.collect::<rusqlite::Result<_>>()?
                };
                let order = merged_order(&existing, &body.ids);
                let moved = order != existing;
                if moved {
                    for (ordinal, id) in order.iter().enumerate() {
                        tx.execute("UPDATE screens SET ordinal = ?1 WHERE id = ?2", (ordinal as i64, id))?;
                    }
                    tx.bump_list_revision()?;
                }
                Ok(Ok((tx.list_in()?, moved)))
            })
            .map_err(write_failed)??;
        if moved {
            feed.announce_list(list.list_revision);
        }
        Ok(list)
    }
}


/// A screen write that did not happen, and what the client is told instead.
#[derive(Debug)]
enum Refused {
    /// No such screen.
    Missing,
    /// The screen moved on since the client's `baseRevision`.
    Stale(Box<Screen>),
    /// The list moved on since the client's `baseListRevision`.
    StaleList(ScreenList),
}

impl From<Refused> for ApiError {
    fn from(refused: Refused) -> Self {
        let conflict = |body: Result<Value, serde_json::Error>| match body {
            Ok(body) => ApiError::with_body(StatusCode::CONFLICT, body),
            Err(_) => ApiError::conflict("conflict"),
        };
        match refused {
            Refused::Missing => ApiError::not_found("screen not found"),
            Refused::Stale(screen) => conflict(serde_json::to_value(ScreenConflict {
                error: "revision_conflict".into(),
                screen: *screen,
            })),
            Refused::StaleList(list) => conflict(serde_json::to_value(ScreenListConflict {
                error: "list_revision_conflict".into(),
                screens: list.screens,
                list_revision: list.list_revision,
            })),
        }
    }
}

/// A database that would not commit — the one failure the user has to be told
/// about, as a `500`.
fn write_failed(error: rusqlite::Error) -> ApiError {
    ApiError::internal(format!("failed to write screens: {error}"))
}

/// The screens' frames on the global feed, tagged `type`.
#[derive(Serialize)]
#[serde(tag = "type")]
enum ScreensFrame<'a> {
    /// One screen changed, or went (`deleted`).
    #[serde(rename = "screens:changed")]
    Changed {
        id: &'a str,
        revision: u64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        deleted: bool,
    },
    /// The list's membership or order changed.
    #[serde(rename = "screens:list", rename_all = "camelCase")]
    List { list_revision: u64 },
}

impl ScreensFrame<'_> {
    fn publish(&self, feed: &Refresh) {
        // Strings and numbers, which always encode.
        if let Ok(frame) = serde_json::to_string(self) {
            feed.publish(frame);
        }
    }
}

/// The screens' frames on the global feed.
trait AnnounceScreensExt {
    fn announce_changed(&self, id: &str, revision: u64, deleted: bool);
    fn announce_list(&self, list_revision: u64);
}

impl AnnounceScreensExt for Refresh {
    /// Tell every open client that one screen changed, or went.
    fn announce_changed(&self, id: &str, revision: u64, deleted: bool) {
        ScreensFrame::Changed { id, revision, deleted }.publish(self);
    }

    /// Tell every open client that the list's membership or order changed.
    fn announce_list(&self, list_revision: u64) {
        ScreensFrame::List { list_revision }.publish(self);
    }
}




/// `wanted` first, as far as it names screens that exist, then every screen it
/// does not name in the order it already had.
fn merged_order(existing: &[String], wanted: &[String]) -> Vec<String> {
    let known: HashSet<&str> = existing.iter().map(String::as_str).collect();
    let mut placed: HashSet<&str> = HashSet::new();
    let mut order: Vec<String> = wanted
        .iter()
        .filter(|id| known.contains(id.as_str()) && placed.insert(id.as_str()))
        .cloned()
        .collect();
    order.extend(existing.iter().filter(|id| !placed.contains(id.as_str())).cloned());
    order
}


/// What the screen routes use of the server's state: where the screens are
/// stored, and the feed every write is announced on.
#[derive(Clone)]
pub struct ScreensState {
    /// The instance's paths, under which the screens live.
    pub paths: Arc<Paths>,
    /// The global feed's inputs, which carry `screens:changed` and `screens:list`.
    pub refresh: Refresh,
}
droppen_http::substate!(ScreensState);

/// Persistent screens, saved pane layouts.
#[api(
    id = "list_screens",
    group = "screens",
    summary = "List screens",
    responses(200 = "Persistent screens (saved pane layouts) and the list revision")
)]
pub async fn list_screens(State(state): State<ScreensState>) -> Json<ScreenList> {
    Json(ScreenStore::of(&state.paths).read_list().await)
}

/// Create a screen holding one empty pane.
#[api(
    id = "create_screen",
    group = "screens",
    summary = "Create a screen",
    responses(
        200 = "Screen created with a single empty pane",
        response(status = 409, body = "ScreenListConflict", description = "baseListRevision is stale; nothing was created and the body carries the current list")
    ),
    drop_default
)]
pub async fn create_screen(State(state): State<ScreensState>, ApiJson(body): ApiJson<ScreenCreate>) -> Result<Json<Screen>, ApiError> {
    ScreenStore::of(&state.paths).create(&state.refresh, body).await.map(Json)
}

/// Update a screen's name, emoji, and/or layout without touching omitted fields.
///
/// Refused with `409` and the current screen when `baseRevision` is not the
/// stored revision.
#[api(
    id = "update_screen",
    group = "screens",
    summary = "Update a screen",
    responses(
        200 = "Screen updated, with its new revision",
        response(status = 409, body = "ScreenConflict", description = "The screen changed since baseRevision; nothing was written and the body carries it as it is now")
    ),
    errors(400 = "Invalid screen emoji, or no baseRevision", 404 = "Screen not found")
)]
pub async fn update_screen(
    State(state): State<ScreensState>,
    ApiPath(id): ApiPath<String>,
    ApiJson(body): ApiJson<ScreenUpdate>,
) -> Result<Json<Screen>, ApiError> {
    ScreenStore::of(&state.paths).update(&state.refresh, &id, body).await.map(Json)
}

/// Delete a screen. The resources its leaves reference are left untouched.
#[api(
    id = "delete_screen",
    group = "screens",
    summary = "Delete a screen",
    responses(
        200 = "Screen deleted; referenced resources are left untouched",
        response(status = 409, body = "ScreenListConflict", description = "baseListRevision is stale; nothing was deleted and the body carries the current list")
    ),
    errors(404 = "Screen not found")
)]
pub async fn delete_screen(
    State(state): State<ScreensState>,
    ApiPath(id): ApiPath<String>,
    ApiQuery(query): ApiQuery<ScreenDeleteQuery>,
) -> Result<Json<SendResult>, ApiError> {
    ScreenStore::of(&state.paths).delete(&state.refresh, &id, query.base_list_revision).await?;
    Ok(Json(SendResult { accepted: true }))
}

/// Put screens in a new order. Screens the request does not name keep their
/// relative order after the ones it does.
#[api(
    id = "reorder_screens",
    group = "screens",
    summary = "Reorder screens",
    responses(
        200 = "The list in its new order",
        response(status = 409, body = "ScreenListConflict", description = "baseListRevision is stale; nothing moved and the body carries the current list")
    ),
    drop_default
)]
pub async fn reorder_screens(State(state): State<ScreensState>, ApiJson(body): ApiJson<ScreenOrder>) -> Result<Json<ScreenList>, ApiError> {
    ScreenStore::of(&state.paths).reorder(&state.refresh, body).await.map(Json)
}

impl ScreensState {
    /// Register this subsystem's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        ScreensState: FromRef<S>,
    {
        router
            .get("/api/screens", list_screens)
            .post("/api/screens", create_screen)
            // A static segment, which the router prefers over `{id}`; screen ids
            // are uuids, so no screen is ever named `order`.
            .put("/api/screens/order", reorder_screens)
            .patch("/api/screens/{id}", update_screen)
            .delete("/api/screens/{id}", delete_screen)
    }
}

#[cfg(test)]
mod tests;

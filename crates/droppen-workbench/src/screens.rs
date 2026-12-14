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

mod layout;
mod routes;
mod store;

use std::time::SystemTime;

#[cfg(test)]
use gotcha::axum::http::StatusCode;
use gotcha::Schematic;
#[cfg(test)]
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

use droppen_base::time::iso8601;
#[cfg(test)]
use droppen_http::error::ApiError;
use droppen_http::openapi_ext::{AnyValue, Optional};
#[cfg(test)]
use droppen_http::refresh::Refresh;
#[cfg(test)]
use droppen_instance::paths::Paths;

pub use layout::ScreenNode;
#[cfg(test)]
use layout::{picker, picker_leaf, PaneContent};
pub use routes::{create_screen, delete_screen, list_screens, reorder_screens, update_screen, ScreensState};
pub use store::ScreenStore;
#[cfg(test)]
use store::{merged_order, parse_emoji, sanitize_title, ScreenJson};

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

#[cfg(test)]
mod tests;

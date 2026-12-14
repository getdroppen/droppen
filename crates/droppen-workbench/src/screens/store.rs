//! The saved screens in the instance database, how a stored row reads back, and the frames a write announces on the global feed.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::LazyLock;

use gotcha::axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use droppen_http::refresh::Refresh;
use droppen_http::error::ApiError;
use droppen_http::openapi_ext::{AnyValue, Optional};
use droppen_instance::paths::Paths;

use super::layout::{picker_leaf, ScreenNode};
use super::{new_id, now, Screen, ScreenConflict, ScreenCreate, ScreenList, ScreenListConflict, ScreenOrder, ScreenUpdate, MAX_EMOJI, MAX_TITLE};

/// Reading a stored screen's JSON.
pub(super) trait ScreenJson {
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

/// A trimmed, length-capped title, or `fallback` when nothing usable was given.
pub(super) fn sanitize_title(value: Option<&str>, fallback: &str) -> String {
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
pub(super) fn parse_emoji(value: &str) -> Result<Option<String>, &'static str> {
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
    pub(super) fn payload(&self) -> String {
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
    pub(super) async fn create(&self, feed: &Refresh, body: ScreenCreate) -> Result<Screen, ApiError> {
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
    pub(super) async fn update(&self, feed: &Refresh, id: &str, body: ScreenUpdate) -> Result<Screen, ApiError> {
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
    pub(super) async fn delete(&self, feed: &Refresh, id: &str, base_list_revision: Option<u64>) -> Result<(), ApiError> {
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
    pub(super) async fn reorder(&self, feed: &Refresh, body: ScreenOrder) -> Result<ScreenList, ApiError> {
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
pub(super) trait AnnounceScreensExt {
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
pub(super) fn merged_order(existing: &[String], wanted: &[String]) -> Vec<String> {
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

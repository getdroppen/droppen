//! In-memory folded state of a followed remote host stream (`Index`, `Status`,
//! or `Feed`), shared by [`super::copies`] and [`super::live`].

use droppen_client::streams::{json_body, FeedCopy, IndexCopy};
use droppen_proto::record::{FMT_FEED_V1, FMT_INDEX_V1, FMT_STATUS_V1};
use serde_json::Value;

use super::copies::MAX_SESSION_BYTES;
use super::store::Kind;

/// A copy being folded (also what the local gateway serves: [`super::live`]).
pub(super) enum Fold {
    Index(IndexCopy),
    Status(Value),
    /// A session, and the size (bytes of JSON) of each of its items: it is
    /// counted as it is folded, and folding stops past [`MAX_SESSION_BYTES`].
    Feed(FeedCopy, Vec<usize>),
}

/// Why a body was not folded in.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum FoldError {
    /// The session copy passed [`MAX_SESSION_BYTES`].
    TooLarge,
    /// The body is not what the stream holds.
    Bad(String),
}

/// The bytes an item takes in the copy (its JSON and a separator).
fn item_size(item: &Value) -> usize {
    serde_json::to_vec(item).map_or(0, |v| v.len()) + 1
}

impl Fold {
    pub(super) fn empty(kind: Kind) -> Self {
        match kind {
            Kind::Index => Fold::Index(IndexCopy::default()),
            Kind::Status => Fold::Status(Value::Null),
            Kind::Session => Fold::Feed(FeedCopy::default(), Vec::new()),
        }
    }

    pub(super) fn restore(kind: Kind, state: &str) -> Option<Self> {
        Some(match kind {
            Kind::Index => Fold::Index(serde_json::from_str(state).ok()?),
            Kind::Status => Fold::Status(serde_json::from_str(state).ok()?),
            Kind::Session => {
                let copy: FeedCopy = serde_json::from_str(state).ok()?;
                let sizes = copy.items.iter().map(item_size).collect();
                Fold::Feed(copy, sizes)
            }
        })
    }

    pub(super) fn apply(&mut self, body: &(u16, Vec<u8>)) -> Result<(), FoldError> {
        match self {
            Fold::Index(copy) => copy.apply(&json_body(FMT_INDEX_V1, body).map_err(FoldError::Bad)?),
            Fold::Status(copy) => *copy = json_body(FMT_STATUS_V1, body).map_err(FoldError::Bad)?,
            Fold::Feed(copy, sizes) => {
                let body = json_body(FMT_FEED_V1, body).map_err(FoldError::Bad)?;
                copy.apply(&body).map_err(FoldError::Bad)?;
                // Replace-from: the items kept are a prefix, the body's come after them.
                let added = body["items"].as_array().map_or(0, Vec::len);
                let kept = copy.items.len().saturating_sub(added);
                if sizes.len() < kept {
                    sizes.clear();
                    sizes.extend(copy.items.iter().map(item_size));
                } else {
                    sizes.truncate(kept);
                    sizes.extend(copy.items[kept..].iter().map(item_size));
                }
                if sizes.iter().sum::<usize>() > MAX_SESSION_BYTES {
                    return Err(FoldError::TooLarge);
                }
            }
        }
        Ok(())
    }

    pub(super) fn to_json(&self) -> String {
        match self {
            Fold::Index(copy) => serde_json::to_string(copy),
            Fold::Status(copy) => serde_json::to_string(copy),
            Fold::Feed(copy, _) => serde_json::to_string(copy),
        }
        .unwrap_or_default()
    }

    /// The bodies that fold, from nothing, into this copy, as a JSON array's
    /// text (the web's folds take them as the agent's own): the gateway's
    /// snapshot (S1-7). A status is its last body; nothing for none yet.
    pub(super) fn snapshot_bodies(&self) -> String {
        use droppen_client::streams::Snapshot;
        match self {
            Fold::Index(copy) => copy.snapshot_bodies(),
            Fold::Status(Value::Null) => "[]".into(),
            Fold::Status(copy) => format!("[{copy}]"),
            Fold::Feed(copy, _) => copy.snapshot_bodies(),
        }
    }
}

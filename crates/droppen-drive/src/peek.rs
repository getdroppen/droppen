//! A glance at one session: what it runs on and whom it answers to, without
//! its transcript.
//!
//! For a page that names a session somewhere else than in its own view (a
//! message another session sent, the session a status receipt is about) and
//! wants a line about it. The session's detail would answer too, but with a
//! page of its transcript for those few words; this reads none of it. The
//! session-list row the page already holds carries the rest (title, activity,
//! working directory, last update).

use std::path::Path;
use std::sync::Arc;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_sessions::{SessionScope, Source};

use crate::agents::store;
use crate::{feed, Drive};

/// What `GET /api/sessions/{source}/{id}/peek` answers: each field only when
/// it is known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SessionPeek {
    /// The model the session last ran with, named as the session's detail
    /// names it (`SessionDetail.cliChoice.model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort it last ran with (`SessionDetail.cliChoice.effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The `<source>/<id>` of the session that started this one through the
    /// agent bus (`start_session`); absent for a session nothing started that
    /// way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// The `<source>/<id>` of the session this one reports back to, beside
    /// `createdBy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_to: Option<String>,
}

/// Peek at session `(source, id)`, or `None` when it does not exist or this
/// server did not make it.
///
/// What it reads: the session's list row, to find it and its scope (the same
/// lookup the detail starts from, cached against the transcript's size and
/// mtime); the tail its model and effort are read from (what `cliChoice`
/// reads, a bounded tail rather than the transcript); and its lineage row, if
/// the agent bus recorded one. Only the two lineage refs are taken from that
/// row: the account and permission mode it also keeps are not answered here.
pub async fn load_session_peek(drive: &Arc<Drive>, source: Source, id: &str) -> Option<SessionPeek> {
    let paths = drive.paths.as_ref();
    let summary = drive.transcripts.find_summary(paths, source, id).await?;
    if summary.scope != SessionScope::Owned {
        return None;
    }
    let running_model = drive.providers.resident_state(source, id).and_then(|state| state.model);
    let account = drive.accounts.session_account_ref(id).await;
    let (_, choice) = feed::cli_choice_of(
        drive,
        source,
        id,
        Path::new(&summary.file_path),
        running_model,
        account.as_ref().map(|a| a.id.as_str()),
    )
    .await;
    let (model, effort) = choice.map(|choice| (choice.model.0, choice.effort.0)).unwrap_or_default();
    let lineage = store::get_meta(paths, source, id);
    let (created_by, report_to) = lineage.map(|meta| (Some(meta.created_by), Some(meta.report_to))).unwrap_or_default();
    Some(SessionPeek {
        model,
        effort,
        created_by,
        report_to,
    })
}

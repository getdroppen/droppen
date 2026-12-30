//! Recent/gone working directories and composer preference routes.

use gotcha::{api, Json, Schematic, State};
use serde::{Deserialize, Serialize};

use super::DriveState;
use crate::composer_prefs::{ComposerChoice, ComposerPrefs};
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
use droppen_sessions::Source;

/// Query for `GET /api/sessions/recent-cwds`.
#[derive(Debug, Clone, Deserialize, Serialize, Schematic)]
pub struct RecentCwdsQuery {
    /// Restrict to one CLI's sessions.
    pub source: Option<Source>,
}

/// The directories recent sessions were started in.
#[derive(Debug, Clone, Deserialize, Serialize, Schematic)]
pub struct RecentCwds {
    /// Absolute paths, most recently started in first.
    pub cwds: Vec<String>,
}

/// Working directories to offer when starting a new session.
#[api(
    id = "recent_cwds",
    group = "sessions",
    summary = "Recently used directories",
    responses(200 = "Working directories recent sessions were started in, newest first")
)]
pub async fn recent_cwds(State(state): State<DriveState>, ApiQuery(query): ApiQuery<RecentCwdsQuery>) -> Json<RecentCwds> {
    let bindings = state.drive.accounts.session_account_map().await;
    let cwds = state.drive.transcripts.recent_cwds(&state.drive.paths, &bindings, query.source).await;
    Json(RecentCwds { cwds })
}

/// The working directories of sessions that are no longer there.
#[derive(Debug, Clone, Deserialize, Serialize, Schematic)]
pub struct GoneCwds {
    /// Absolute paths, sorted.
    pub cwds: Vec<String>,
}

/// Working directories the new-session picker no longer offers.
#[api(
    id = "gone_cwds",
    group = "sessions",
    summary = "Directories that are gone",
    responses(200 = "Working directories of this machine's sessions that are no longer directories, sorted, as looked at within the last half minute")
)]
pub async fn gone_cwds(State(state): State<DriveState>) -> Json<GoneCwds> {
    let drive = &state.drive;
    let cwds = drive
        .gone_dirs
        .answer(|| async {
            let bindings = drive.accounts.session_account_map().await;
            drive.transcripts.session_cwds(&drive.paths, &bindings).await
        })
        .await;
    Json(GoneCwds { cwds })
}

/// Composer model/effort/permission choices, shared across devices.
#[api(
    id = "composer_prefs",
    group = "prefs",
    summary = "Composer preferences",
    responses(200 = "Composer model/effort/permission choices, shared across devices")
)]
pub async fn composer_prefs(State(state): State<DriveState>) -> Json<ComposerPrefs> {
    Json(state.drive.composer.read().await)
}

/// One session's remembered composer choice, unaffected by the 300-entry bulk
/// snapshot cap on `GET /api/composer-prefs`.
#[api(
    id = "get_composer_session",
    group = "prefs",
    summary = "Get a session's composer choice",
    responses(200 = "Remembered composer choice for the session, or an empty object when none is stored"),
    drop_default
)]
pub async fn get_composer_session(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
) -> Result<Json<ComposerChoice>, ApiError> {
    if id.chars().count() > 200 {
        return Err(ApiError::bad_request("session id is too long"));
    }
    Ok(Json(state.drive.composer.session(source, &id).unwrap_or_default()))
}

/// Update the source default.
#[api(
    id = "put_composer_default",
    group = "prefs",
    summary = "Set a source's composer default",
    responses(200 = "Updated composer prefs (source default)"),
    drop_default
)]
pub async fn put_composer_default(
    State(state): State<DriveState>,
    ApiPath(source): ApiPath<Source>,
    ApiJson(body): ApiJson<ComposerChoice>,
) -> Result<Json<ComposerPrefs>, ApiError> {
    state
        .drive
        .composer
        .update(source, state.drive.providers.model_rule(source), None, &body)
        .await
        .map(Json)
        .map_err(|error| ApiError::bad_request(error.to_string()))
}

/// Whether a session composer pick also updates the source default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefScope {
    SessionAndDefault,
    SessionOnly,
}

/// Update one session's entry, and the source default with it.
#[api(
    id = "put_composer_session",
    group = "prefs",
    summary = "Set a session's composer choice",
    responses(200 = "Updated composer prefs (session entry + source default)"),
    errors(409 = "Archived session cannot select a dangerous permission mode; unarchive it first"),
    drop_default
)]
pub async fn put_composer_session(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
    ApiJson(body): ApiJson<ComposerChoice>,
) -> Result<Json<ComposerPrefs>, ApiError> {
    save_session_prefs(&state, source, &id, &body, PrefScope::SessionAndDefault)
        .await
        .map(Json)
}

/// Update one session's entry alone: what a new session starts with stays as
/// it is.
///
/// A path of its own, not a query on `PUT /api/composer-prefs/{source}/{id}`:
/// a server from before it refuses a path it does not have, and would ignore a
/// query and change the default too.
#[api(
    id = "put_composer_session_only",
    group = "prefs",
    summary = "Set a session's composer choice, and no default",
    responses(200 = "Updated composer prefs (session entry)"),
    errors(409 = "Archived session cannot select a dangerous permission mode; unarchive it first"),
    drop_default
)]
pub async fn put_composer_session_only(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
    ApiJson(body): ApiJson<ComposerChoice>,
) -> Result<Json<ComposerPrefs>, ApiError> {
    save_session_prefs(&state, source, &id, &body, PrefScope::SessionOnly)
        .await
        .map(Json)
}

/// Validate and persist a session composer choice, refusing dangerous
/// permission modes on archived sessions before mutating stored prefs or
/// defaults.
async fn save_session_prefs(
    state: &DriveState,
    source: Source,
    id: &str,
    body: &ComposerChoice,
    scope: PrefScope,
) -> Result<ComposerPrefs, ApiError> {
    if id.chars().count() > 200 {
        return Err(ApiError::bad_request("session id is too long"));
    }
    let rule = state.drive.providers.model_rule(source);
    // Validate BEFORE checking archived state or notifying the provider so an
    // invalid request still answers 400 and never mutates stored state, a live
    // process, or an offline transcript.
    crate::routes::validate_flags(rule, body.model.as_deref(), body.effort.as_deref(), body.permission.as_deref())
        .map_err(ApiError::bad_request)?;
    // A session that still has an active transcript copy (e.g. a two-file
    // duplicate) remains active and can still change its permission mode.
    if body.permission.as_deref().is_some_and(crate::composer_prefs::is_dangerous)
        && state.drive.transcripts.is_archived(&state.drive.paths, source, id).await
        && state.drive.transcripts.find_file(&state.drive.paths, source, id).await.is_none()
    {
        return Err(ApiError::conflict(
            "cannot select a dangerous permission mode for an archived session; unarchive it first",
        ));
    }
    let updated = match scope {
        PrefScope::SessionAndDefault => state.drive.composer.update(source, rule, Some(id), body).await,
        PrefScope::SessionOnly => state.drive.composer.update_session(source, rule, id, body).await,
    }
    .map_err(|error| ApiError::bad_request(error.to_string()))?;
    session_picked(state, source, id, body, &updated);
    Ok(updated)
}

/// Act on `body`, picked for session `id` and stored by now, as `updated` says.
fn session_picked(state: &DriveState, source: Source, id: &str, body: &ComposerChoice, updated: &ComposerPrefs) {
    // Told to the session's process as well as stored: an ACP session going
    // into Turbo or out of it restarts its process with or without the
    // agent's skip-all flag, between turns, without waiting for a message.
    // With the model and effort the session's next message will carry — its
    // own pick, else the source default — so a Claude process is not switched
    // to the mode in place when that message restarts it anyway.
    if let Some(permission) = body.permission.as_deref() {
        let session = state.drive.composer.session(source, id);
        let default = updated.defaults.get(source.as_str());
        let picked = |field: fn(&ComposerChoice) -> Option<&str>| session.as_ref().and_then(field).or_else(|| default.and_then(field));
        let choice = droppen_provider::PickedChoice {
            permission,
            model: picked(|choice| choice.model.as_deref()),
            effort: picked(|choice| choice.effort.as_deref()),
        };
        state.drive.providers.choice_picked(source, id, choice);
    }
    // N6 + R3-G: a valid composer preference save clears ONLY the stale-setting
    // notice banners matching the fields actually updated, preserving unrelated
    // notices (such as startup-child idle retirement notices or other fields).
    if body.model.0.is_some() || body.effort.0.is_some() || body.permission.0.is_some() {
        state
            .drive
            .injections
            .host
            .clear_notices_matching(source, id, |msg| notice_cleared_by_choice(msg, body));
    }
}

/// Whether saving `choice` resolves notice `msg` (R3-G: never clears unrelated
/// notices such as startup-child retirement notices or unaffected setting fields).
pub(super) fn notice_cleared_by_choice(msg: &str, choice: &ComposerChoice) -> bool {
    let any_setting = choice.model.0.is_some() || choice.effort.0.is_some() || choice.permission.0.is_some();
    (choice.model.0.is_some() && msg.starts_with("Skipped saved model "))
        || (choice.effort.0.is_some() && msg.starts_with("Skipped saved effort "))
        || (choice.permission.0.is_some() && (msg.starts_with("Skipped saved permission mode ") || msg.starts_with("Skipped saved Turbo mode ")))
        || (any_setting && msg.starts_with("Could not verify saved settings "))
}

//! Regression tests for refusing dangerous permission picks on archived
//! sessions while preserving safe picks, models, effort, and active sessions.

use super::*;
use crate::composer_prefs::ComposerChoice;
use crate::routes::{put_composer_session, put_composer_session_only};
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::openapi_ext::Optional;
use gotcha::axum::http::StatusCode;
use gotcha::State;

fn choice(model: Option<&str>, effort: Option<&str>, permission: Option<&str>) -> ComposerChoice {
    ComposerChoice {
        model: Optional(model.map(str::to_owned)),
        effort: Optional(effort.map(str::to_owned)),
        permission: Optional(permission.map(str::to_owned)),
        updated_at: Optional(None),
    }
}

#[tokio::test]
async fn archived_session_refuses_dangerous_permission_on_both_routes_without_mutating_store_or_default() {
    let (_dir, state) = state();
    let source = fake::SOURCE;
    let id = "archived-danger-1";

    // Seed an existing safe session choice and source default.
    put_composer_session(
        State(state.clone()),
        ApiPath((source, id.to_string())),
        ApiJson(choice(Some("opus"), Some("high"), Some("plan"))),
    )
    .await
    .expect("safe pick on archived session succeeds");
    let before_all = state.drive.composer.read().await;
    let before_default = before_all.defaults.get(source.as_str()).cloned().expect("default");
    let before_session = state.drive.composer.session(source, id).expect("session choice");

    for dangerous in [
        "yolo",
        "YOLO",
        "turbo",
        "bypassPermissions",
        "danger-full-access",
        "bypass-all",
        "full-access",
    ] {
        let patch = choice(Some("sonnet"), Some("low"), Some(dangerous));

        let err = put_composer_session(State(state.clone()), ApiPath((source, id.to_string())), ApiJson(patch.clone()))
            .await
            .expect_err("put_composer_session must reject dangerous permission on archived session");
        assert_eq!(err.status(), StatusCode::CONFLICT, "dangerous={dangerous}");
        assert!(
            err.body().to_string().to_ascii_lowercase().contains("unarchive"),
            "error must tell caller to unarchive first for {dangerous}: {}",
            err.body()
        );

        let err_only = put_composer_session_only(State(state.clone()), ApiPath((source, id.to_string())), ApiJson(patch))
            .await
            .expect_err("put_composer_session_only must reject dangerous permission on archived session");
        assert_eq!(err_only.status(), StatusCode::CONFLICT, "session-only dangerous={dangerous}");
        assert!(
            err_only.body().to_string().to_ascii_lowercase().contains("unarchive"),
            "session-only error must tell caller to unarchive first for {dangerous}: {}",
            err_only.body()
        );
    }

    // Invalid permission syntax still returns 400 rather than 409.
    let bad = put_composer_session(
        State(state.clone()),
        ApiPath((source, id.to_string())),
        ApiJson(choice(None, None, Some("--yolo"))),
    )
    .await
    .expect_err("invalid permission syntax returns 400");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Neither the session row nor the source default changed.
    assert_eq!(state.drive.composer.session(source, id), Some(before_session));
    let after_all = state.drive.composer.read().await;
    assert_eq!(after_all.defaults.get(source.as_str()), Some(&before_default));
}

#[tokio::test]
async fn archived_session_still_accepts_safe_permissions_model_and_effort() {
    let (_dir, state) = state();
    let source = fake::SOURCE;
    let id = "archived-safe-1";

    for perm in ["plan", "accept-edits", "default"] {
        let res = put_composer_session_only(
            State(state.clone()),
            ApiPath((source, id.to_string())),
            ApiJson(choice(None, None, Some(perm))),
        )
        .await
        .expect("safe permission on archived session must succeed");
        assert_eq!(res.0.sessions[&format!("{source}/{id}")].permission.as_deref(), Some(perm));
    }

    let res = put_composer_session(
        State(state.clone()),
        ApiPath((source, id.to_string())),
        ApiJson(choice(Some("sonnet"), Some("medium"), None)),
    )
    .await
    .expect("model and effort on archived session must succeed");
    let saved = &res.0.sessions[&format!("{source}/{id}")];
    assert_eq!(saved.model.as_deref(), Some("sonnet"));
    assert_eq!(saved.effort.as_deref(), Some("medium"));
    assert_eq!(saved.permission.as_deref(), Some("default"));
}

#[tokio::test]
async fn active_session_still_accepts_dangerous_permissions() {
    let (_dir, state) = state();
    let source = fake::SOURCE;
    let id = "active-danger-1";

    let res = put_composer_session(
        State(state.clone()),
        ApiPath((source, id.to_string())),
        ApiJson(choice(None, None, Some("yolo"))),
    )
    .await
    .expect("active session accepts yolo");
    assert_eq!(res.0.sessions[&format!("{source}/{id}")].permission.as_deref(), Some("yolo"));

    let res_only = put_composer_session_only(
        State(state.clone()),
        ApiPath((source, id.to_string())),
        ApiJson(choice(None, None, Some("turbo"))),
    )
    .await
    .expect("active session accepts turbo via session-only");
    assert_eq!(res_only.0.sessions[&format!("{source}/{id}")].permission.as_deref(), Some("turbo"));
}

#[tokio::test]
async fn two_file_session_with_active_copy_still_accepts_dangerous_permissions() {
    let (_dir, state) = state();
    let source = fake::SOURCE;
    let id = "archived-both-1";
    // Create an active transcript copy alongside the archived id so both
    // `is_archived` and `find_file` are true.
    let active_dir = state.drive.paths.data_dir().join("fake-sessions");
    std::fs::create_dir_all(&active_dir).expect("fake sessions dir");
    std::fs::write(active_dir.join(format!("{id}.jsonl")), "opus\n").expect("active fake transcript");

    let res = put_composer_session(
        State(state.clone()),
        ApiPath((source, id.to_string())),
        ApiJson(choice(None, None, Some("yolo"))),
    )
    .await
    .expect("two-file session with active copy must still accept yolo");
    assert_eq!(res.0.sessions[&format!("{source}/{id}")].permission.as_deref(), Some("yolo"));

    let res_only = put_composer_session_only(
        State(state.clone()),
        ApiPath((source, id.to_string())),
        ApiJson(choice(None, None, Some("turbo"))),
    )
    .await
    .expect("two-file session with active copy must still accept turbo");
    assert_eq!(res_only.0.sessions[&format!("{source}/{id}")].permission.as_deref(), Some("turbo"));
}

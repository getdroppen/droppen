//! The screens' HTTP routes, which hand every read and write to [`ScreenStore`].

use std::sync::Arc;

use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, State};

use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
use droppen_http::refresh::Refresh;
use droppen_http::SendResult;
use droppen_instance::paths::Paths;

use super::{Screen, ScreenConflict, ScreenCreate, ScreenDeleteQuery, ScreenList, ScreenListConflict, ScreenOrder, ScreenStore, ScreenUpdate};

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
    ScreenStore::of(&state.paths)
        .delete(&state.refresh, &id, query.base_list_revision)
        .await?;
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

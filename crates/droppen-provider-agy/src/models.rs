//! Antigravity (`agy`) model, effort ladder, and permission mode discovery.

use std::sync::Arc;

use droppen_acp::options::{build_models, build_permissions, ACP_MODEL_PATTERN};
use droppen_http::openapi_ext::Optional;
use droppen_provider::models::{ModelList, ModelListSource, ModelRule, Models, ModelsQuery, StartedOn, TURBO_PERMISSION};
use futures_util::future::BoxFuture;

use crate::AgyRuns;

/// Known Antigravity permission modes.
const KNOWN_PERMISSIONS: [&str; 5] = ["accept-edits", "auto", "plan", "default", TURBO_PERMISSION];

/// Antigravity's [`Models`] implementation, scoped per login (local or stored
/// account) so each account advertises its own models and effort ladders.
pub(crate) struct AgyModels {
    runs: Arc<AgyRuns>,
}

impl AgyModels {
    pub(crate) fn new(runs: Arc<AgyRuns>) -> Self {
        Self { runs }
    }

    async fn login_models(&self, account_id: Option<&str>) -> ModelList {
        let fallback = || ModelList {
            models: Vec::new(),
            source: ModelListSource::Fallback,
            hidden: Optional(None),
            permissions: Optional(None),
            default_permission: Optional(None),
        };
        let offered = match self.runs.options_for(account_id).await {
            Ok(offered) => offered,
            Err(error) => {
                tracing::info!(account = ?account_id, %error, "cannot read Antigravity models");
                return fallback();
            }
        };
        let shown = |text: &str| droppen_base::text::clip(text, 64);
        let usable = |id: &str| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_whitespace);
        let (models, hidden) = build_models(&offered.options, &offered.available_models, shown, usable);
        let (permissions, default_permission) = build_permissions(&offered.options, offered.modes.as_ref(), true, shown, usable);
        ModelList {
            models,
            source: ModelListSource::Cache,
            hidden: Optional((hidden > 0).then_some(hidden)),
            permissions: Optional((!permissions.is_empty()).then_some(permissions)),
            default_permission: Optional(default_permission),
        }
    }
}

impl Models for AgyModels {
    fn list<'a>(&'a self, query: &'a ModelsQuery) -> BoxFuture<'a, Result<ModelList, String>> {
        Box::pin(async move { Ok(self.login_models(query.account_id.as_deref()).await) })
    }

    fn ids<'a>(&'a self, account_id: Option<&'a str>) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            self.login_models(account_id)
                .await
                .models
                .into_iter()
                .map(|m| m.id)
                .collect()
        })
    }

    fn accepted_efforts<'a>(&'a self, _model: Option<&'a str>) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(std::future::ready(None))
    }

    fn permission_is_known(&self, permission: &str) -> bool {
        KNOWN_PERMISSIONS.contains(&permission)
    }

    fn account_model<'a>(&'a self, _account_id: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }

    fn started_on<'a>(
        &'a self,
        _query: &'a ModelsQuery,
        id: &'a str,
        model: Option<&'a str>,
        effort: Option<&'a str>,
    ) -> BoxFuture<'a, StartedOn> {
        Box::pin(async move { self.runs.started_on(id, model, effort).await })
    }

    fn model_rule(&self) -> ModelRule {
        ModelRule::new(ACP_MODEL_PATTERN, 200)
    }
}

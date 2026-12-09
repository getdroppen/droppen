//! Antigravity (`agy`) model, effort ladder, and permission mode discovery.

use std::sync::Arc;

use droppen_acp::options::{build_model_list, empty_model_list, ACP_MODEL_PATTERN};
use droppen_provider::models::{ModelList, ModelRule, Models, ModelsQuery, StartedOn, TURBO_PERMISSION};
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
        let offered = match self.runs.options_for(account_id).await {
            Ok(offered) => offered,
            Err(error) => {
                tracing::info!(account = ?account_id, %error, "cannot read Antigravity models");
                return empty_model_list();
            }
        };
        let shown = |text: &str| droppen_base::text::clip(text, 64);
        let usable = |id: &str| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_whitespace);
        build_model_list(&offered, true, shown, usable)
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

    fn permission_is_known(&self, permission: &str) -> bool {
        KNOWN_PERMISSIONS.contains(&permission)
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

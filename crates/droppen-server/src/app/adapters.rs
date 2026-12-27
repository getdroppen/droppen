//! Port adapters wired at the entry crate: ports declared by one crate and
//! answered by another crate's types.

use std::sync::Arc;

use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_sessions::account::{RotationOutcome, RotationTrigger};
use droppen_sessions::{DriverStates, InjectionRunState, Source, TranscriptSources};

/// The drivers' alerts, sent by [`droppen_notify::push`]: Web Push to every subscribed
/// browser, and the Bark endpoint too for a question or a rotation. Each push
/// function spawns its sending and returns, as [`droppen_provider::Alerts`] asks.
pub(super) struct PushAlerts {
    /// What the alerts read the session's row through.
    pub(super) transcripts: TranscriptSources,
}

impl droppen_provider::Alerts for PushAlerts {
    fn turn(&self, paths: Arc<Paths>, source: Source, id: String, outcome: InjectionRunState, error: Option<String>, _interrupted: bool, driver: DriverStates) {
        droppen_notify::push::notify_turn(paths, self.transcripts.clone(), source, id, outcome, error, driver);
    }

    fn question(&self, paths: Arc<Paths>, source: Source, id: String, question: String) {
        droppen_notify::push::notify_question(paths, self.transcripts.clone(), source, id, question);
    }

    fn rotation(&self, paths: Arc<Paths>, source: Source, id: String, outcome: RotationOutcome, trigger: RotationTrigger, text: String) {
        droppen_notify::push::notify_rotation(paths, self.transcripts.clone(), source, id, outcome, trigger, text);
    }

    fn retire_timeout(&self, paths: Arc<Paths>, source: Source, id: String, message: String) {
        droppen_notify::push::notify_retire_timeout(paths, self.transcripts.clone(), source, id, message);
    }
}

/// The link's push channels, as [`droppen_notify::push`] runs them: the VAPID renewal
/// in the instance's state database, and the account alerts to Web Push and
/// Bark. `notify_account_change` spawns its sending and returns, as
/// [`droppen_agent::link::LinkHost::account_change`] asks.
pub(crate) struct PushLinkHost;

impl droppen_agent::link::LinkHost for PushLinkHost {
    fn renew_push_keys<'a>(&'a self, paths: &'a Paths) -> futures_util::future::BoxFuture<'a, std::io::Result<usize>> {
        Box::pin(droppen_notify::push::store::renew_vapid(paths))
    }

    fn account_change(&self, paths: Arc<Paths>, title: String, body: String) {
        droppen_notify::push::notify_account_change(paths, title, body);
    }
}

/// The plugin host's status, for the session-list socket's opening `settings`
/// frame: the same reading `/api/settings` takes.
pub(crate) struct PluginHost(pub(crate) Arc<droppen_plugins::Plugins>);

impl droppen_drive::feed::global::PluginStatuses for PluginHost {
    fn status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>> {
        Box::pin(self.0.status_async())
    }

    fn cloud_status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>> {
        Box::pin(self.0.cloud_status_async())
    }

    fn is_cloud_enabled<'a>(&'a self, id: &'a str) -> futures_util::future::BoxFuture<'a, bool> {
        let id = id.to_string();
        Box::pin(self.0.is_cloud_enabled_async(id))
    }
}

/// The notify channel, as a claude spawn's environment gains it: the
/// `droppen-notify` program on its `PATH`, this server's address and a token
/// for the session, when the channel is on (see [`droppen_notify::notify::inject`]).
pub(crate) struct NotifyDecoration {
    /// Where the channel's settings and secret are stored.
    paths: Arc<Paths>,
    /// This server's own instance directory: its port and the program.
    instance: InstanceDirs,
    /// Which of the schedule tools a session's agent bus offers.
    schedules: droppen_http::config::AgentSchedules,
}

impl NotifyDecoration {
    /// [`NotifyDecoration::offering`] all of them.
    #[cfg(test)]
    pub(crate) fn new(paths: Arc<Paths>, instance: InstanceDirs) -> Arc<Self> {
        Self::offering(paths, instance, droppen_http::config::AgentSchedules::Manage)
    }

    /// The channel of the server at `paths` and `instance`, its sessions
    /// offered what `schedules` says of the schedule tools.
    pub(crate) fn offering(paths: Arc<Paths>, instance: InstanceDirs, schedules: droppen_http::config::AgentSchedules) -> Arc<Self> {
        Arc::new(Self { paths, instance, schedules })
    }
}

impl droppen_provider::SpawnDecoration for NotifyDecoration {
    fn decorate<'a>(&'a self, source: Source, id: &'a str, env: &'a mut droppen_base::process_env::Env) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(droppen_notify::notify::inject::decorate(&self.paths, &self.instance, source, id, env))
    }

    fn mcp_servers<'a>(&'a self, source: Source, id: &'a str) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        Box::pin(async move {
            droppen_drive::agents::mcp_server_for(&self.paths, &self.instance, self.schedules, source, id)
                .await
                .into_iter()
                .collect()
        })
    }

    fn extra_mcp_servers<'a>(&'a self, source: Source, id: &'a str, agent: &'a str) -> futures_util::future::BoxFuture<'a, droppen_provider::ExtraMcp> {
        Box::pin(droppen_drive::mcp::attach::extra_for(&self.paths, &self.instance, source, id, agent))
    }

    fn extra_mcp_specs<'a>(&'a self, agent: &'a str) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        Box::pin(async move { droppen_drive::mcp::attach::specs_for(&self.paths, agent) })
    }

    fn rehydrate_mcp_lease(
        &self,
        source: Source,
        id: &str,
        agent: &str,
        tokens: &[String],
    ) -> Option<std::sync::Arc<dyn droppen_provider::McpLease>> {
        droppen_drive::mcp::attach::rehydrate_lease(&self.paths, &self.instance, source, id, agent, tokens)
    }

    fn pending_mcp_servers<'a>(&'a self, _source: Source) -> futures_util::future::BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        Box::pin(async move {
            droppen_drive::agents::pending_mcp_server_for(&self.paths, &self.instance, self.schedules)
                .await
                .into_iter()
                .collect()
        })
    }
}

/// The link's streams read the account bindings, the drivers and the drafts
/// from the drive, as the session list does.
impl crate::stream_source::LiveSessions for droppen_drive::Drive {
    fn bindings(&self) -> futures_util::future::BoxFuture<'_, std::collections::BTreeMap<String, String>> {
        Box::pin(self.accounts.session_account_map())
    }

    fn driver_states(&self) -> DriverStates {
        self.providers.driver_states()
    }

    fn drafts(&self, source: Source, id: &str) -> Option<Box<dyn droppen_agent::streams::source::DraftFeed>> {
        self.providers
            .draft_watch(source, id)
            .map(|rx| Box::new(DraftWatch(rx)) as Box<dyn droppen_agent::streams::source::DraftFeed>)
    }
}

/// A claude session's draft, as its driver publishes it.
struct DraftWatch(tokio::sync::watch::Receiver<droppen_provider::drafts::Draft>);

impl droppen_agent::streams::source::DraftFeed for DraftWatch {
    fn changed(&mut self) -> futures_util::future::BoxFuture<'_, bool> {
        Box::pin(async move { tokio::sync::watch::Receiver::changed(&mut self.0).await.is_ok() })
    }

    fn seen(&mut self) -> droppen_agent::streams::source::Draft {
        let draft = self.0.borrow_and_update().clone();
        droppen_agent::streams::source::Draft {
            v: draft.v,
            body: serde_json::to_value(&draft).unwrap_or(serde_json::Value::Null),
        }
    }
}

//! Per-turn model, effort, and permission-mode configuration for an ACP driver.

use std::time::Duration;

use droppen_provider::{LivePermission, LivePermissionPolicy};
use droppen_sessions::Source;

use crate::protocol::{category, option_for, ConfigOption};
use crate::sessions::Record;

use super::{current_mode, Driver, Message};

/// How long a model or effort switch may take before the agent is taken for
/// dead: nothing else reaches it until that answer comes.
const CONFIG_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(5) } else { Duration::from_secs(60) };

/// One `session/request_permission` currently awaiting the user's choice.
/// Why a message's model or effort was not set.
pub(super) enum Unset {
    /// The agent has no such value, or refused it: the message fails, and the
    /// session goes on.
    Refused(String),
    /// The agent did not answer: the message fails, and the agent is taken for
    /// dead.
    Silent(String),
}

impl Driver {
    /// Set the session's model, effort and permission mode to what the message
    /// picked, where they differ: `session/set_config_option` (or legacy
    /// `session/set_mode`), answered within [`CONFIG_TIMEOUT`].
    pub(super) async fn configure(&mut self, message: &Message) -> Result<(), Unset> {
        let name = self.agent.name.clone();
        let mut model_switched = false;
        if let Some(wanted) = message.model.as_deref() {
            let Some(option) = option_for(&self.state.options, category::MODEL).cloned() else {
                return Err(Unset::Refused(format!("{name} offers no model to choose")));
            };
            if option.current_value.as_deref() != Some(wanted) {
                if !option.accepts(wanted) {
                    return Err(Unset::Refused(format!(
                        "{name} has no model \"{wanted}\"; it offers {}",
                        crate::offered_values(&option)
                    )));
                }
                self.set_option(&name, "model", &option.id, wanted).await?;
                model_switched = true;
            }
        }
        if let Some(wanted) = message.effort.as_deref() {
            if let Err(unset) = self.set_effort(&name, wanted, model_switched).await {
                if model_switched {
                    // The switch it did make is what the session runs on now.
                    self.record_choice().await;
                }
                return Err(unset);
            }
        }
        let current = current_mode(&self.state.options, self.state.modes.as_ref());
        match self.runs.host.live_permission(
            Source::Acp,
            &self.id,
            message.permission.as_deref(),
            current.as_deref(),
            LivePermissionPolicy::TightenDangerous,
        ) {
            LivePermission::KeepLive => {}
            LivePermission::Explicit(picked) => {
                self.set_permission_mode(&name, &picked).await?;
            }
            LivePermission::Stored(picked) => {
                self.apply_stored_permission(&name, &picked, current.as_deref()).await?;
            }
        }
        // Published with the turn's start or its failure, not here: the session
        // reads as starting in between ([`State::preparing`]).
        Ok(())
    }

    /// Apply a stored permission pick resolved at turn start.
    ///
    /// If the agent still offers `picked`, switches via [`Self::set_permission_mode`].
    /// Otherwise delegates to [`droppen_provider::RunHost::reject_or_clear_stale_live_permission`].
    async fn apply_stored_permission(&mut self, name: &str, picked: &str, current: Option<&str>) -> Result<(), Unset> {
        let offered = if let Some(option) = option_for(&self.state.options, category::MODE) {
            option.accepts(picked)
        } else if let Some(modes) = &self.state.modes {
            modes.accepts(picked)
        } else {
            false
        };
        if offered {
            return self.set_permission_mode(name, picked).await;
        }
        self.runs
            .host
            .reject_or_clear_stale_live_permission(Source::Acp, &self.id, name, picked, current)
            .map_err(Unset::Refused)
    }

    /// Set the session's effort to `wanted`, where it differs, on the ladder of
    /// the model it now runs: a model switch (`model_switched`) may have
    /// narrowed that ladder, or taken it away. Never another rung than the one
    /// asked for: the turn would run at an effort nobody picked.
    async fn set_effort(&mut self, name: &str, wanted: &str, model_switched: bool) -> Result<(), Unset> {
        let model = option_for(&self.state.options, category::MODEL).and_then(|option| option.current_value.clone());
        match option_for(&self.state.options, category::THOUGHT_LEVEL).cloned() {
            Some(option) if !option.accepts(wanted) => {
                let efforts: Vec<String> = option.values().iter().map(|value| value.value.clone()).collect();
                Err(Unset::Refused(match model.as_deref() {
                    Some(model) => crate::no_effort(name, wanted, model, &efforts),
                    None => format!("{name} has no effort \"{wanted}\"; it offers {}", crate::offered_values(&option)),
                }))
            }
            Some(option) => {
                if option.current_value.as_deref() != Some(wanted) {
                    self.set_option(name, "effort", &option.id, wanted).await?;
                }
                Ok(())
            }
            None => Err(Unset::Refused(match model.as_deref().filter(|_| model_switched) {
                Some(model) => crate::no_effort(name, wanted, model, &[]),
                None => format!("{name} offers no effort to choose"),
            })),
        }
    }

    /// Set the session's permission mode to `wanted`, where it differs:
    /// `session/set_config_option` on its `mode` option, or legacy
    /// `session/set_mode`.
    pub(super) async fn set_permission_mode(&mut self, name: &str, wanted: &str) -> Result<(), Unset> {
        if let Some(option) = option_for(&self.state.options, category::MODE).cloned() {
            if option.current_value.as_deref() != Some(wanted) {
                if !option.accepts(wanted) {
                    return Err(Unset::Refused(format!("{name} has no permission mode \"{wanted}\"")));
                }
                self.set_option(name, "permission mode", &option.id, wanted).await?;
            }
        } else if let Some(modes) = self.state.modes.clone() {
            if modes.current_mode_id != wanted {
                if !modes.accepts(wanted) {
                    return Err(Unset::Refused(format!("{name} has no permission mode \"{wanted}\"")));
                }
                self.set_mode(name, wanted).await?;
            }
        } else {
            return Err(Unset::Refused(format!("{name} offers no permission mode to choose")));
        }
        Ok(())
    }

    async fn set_option(&mut self, name: &str, what: &str, option_id: &str, wanted: &str) -> Result<(), Unset> {
        let switched = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_config_option(&self.agent_session, option_id, wanted)).await;
        let options = match switched {
            Ok(Ok(options)) => options,
            Ok(Err(error)) => return Err(Unset::Refused(format!("{name} did not switch its {what} to {wanted}: {error}"))),
            Err(_) => {
                return Err(Unset::Silent(format!(
                    "{name} did not answer a switch of its {what} to {wanted} within {}s; it was stopped",
                    CONFIG_TIMEOUT.as_secs()
                )))
            }
        };
        if options.is_empty() {
            // An agent that answers without the list: the value it took.
            if let Some(changed) = self.state.options.iter_mut().find(|candidate| candidate.id == option_id) {
                changed.current_value = Some(wanted.to_string());
            }
            self.state.sync_modes_from_options();
        } else {
            self.options_changed(options);
        }
        Ok(())
    }

    async fn set_mode(&mut self, name: &str, wanted: &str) -> Result<(), Unset> {
        let switched = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_mode(&self.agent_session, wanted)).await;
        match switched {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(Unset::Refused(format!("{name} did not switch its permission mode to {wanted}: {error}"))),
            Err(_) => {
                return Err(Unset::Silent(format!(
                    "{name} did not answer a switch of its permission mode to {wanted} within {}s; it was stopped",
                    CONFIG_TIMEOUT.as_secs()
                )))
            }
        }
        self.state.current_mode_changed(wanted);
        Ok(())
    }

    /// The session's options as the agent now reports them.
    fn options_changed(&mut self, options: Vec<ConfigOption>) {
        self.state.options = options;
        self.state.sync_modes_from_options();
    }

    /// Write down which model, effort and permission mode the session runs on,
    /// when that is news: what the composer shows for a session it reopens. A
    /// value the model list would leave out ([`crate::AcpRuns::acp_id_shown`])
    /// is left out here too.
    pub(super) async fn record_choice(&mut self) {
        let current = |category: &str| {
            option_for(&self.state.options, category)
                .and_then(|option| option.current_value.clone())
                .filter(|value| self.runs.acp_id_shown(value))
        };
        let permission = current_mode(&self.state.options, self.state.modes.as_ref())
            .filter(|value| droppen_provider::models::valid_permission(value) && self.runs.acp_id_shown(value));
        let choice = (current(category::MODEL), current(category::THOUGHT_LEVEL), permission);
        if choice == (None, None, None) || self.recorded_choice.as_ref() == Some(&choice) {
            return;
        }
        self.transcript
            .append(&[Record::Config {
                model: choice.0.as_deref(),
                effort: choice.1.as_deref(),
                permission: choice.2.as_deref(),
            }
            .stamped()])
            .await;
        self.recorded_choice = Some(choice);
    }
}

//! Message construction, per-message option and choice validation, and
//! cold-reopen pick application for ACP sessions.

use droppen_provider::common::new_uuid;
use droppen_provider::{AccountChoice, InjectError, SendOptions};

use crate::agents::AcpAgent;
use crate::driver::Message;
use crate::models;
use crate::protocol::{category, option_for, ConfigOption, SessionModes};

pub(super) fn message(text: &str, options: &SendOptions) -> Message {
    let picked = |value: &Option<String>| value.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned);
    Message {
        id: options.message_id.clone().unwrap_or_else(new_uuid),
        text: text.to_string(),
        images: options.images.clone(),
        files: options.files.clone(),
        model: picked(&options.model),
        effort: picked(&options.effort),
        permission: picked(&options.permission),
    }
}

/// Refuse what an ACP session cannot do differently per message.
///
/// An ACP agent has no accounts here and cannot run instant chats; a request
/// that asks for either is refused rather than quietly run on something else.
/// Its model, effort and permission mode are its own configuration options (or
/// legacy session modes), checked against what it publishes ([`check_choice`]).
pub(super) fn check_options(agent: &AcpAgent, options: &SendOptions) -> Result<(), InjectError> {
    let name = &agent.name;
    if options.account.named().is_some() || matches!(options.account, AccountChoice::Rule(_)) {
        return Err(InjectError::message(format!(
            "{name} runs on its own configuration; there is no account to choose"
        )));
    }
    if options.chat {
        return Err(InjectError::message(format!(
            "instant chats run on Claude Code, Codex or an API provider, not {name}"
        )));
    }
    Ok(())
}

/// Refuse a model, effort or permission mode the agent does not offer, when
/// what it offers is known; with nothing known yet, the agent itself answers
/// when it is set. A refusal names what the agent does offer.
///
/// When a message is switching to a different model, the new model may publish
/// a different `thought_level` ladder (or omit it altogether): `effort` is
/// checked against that model's own ladder where the agent publishes one
/// ([`check_switched_effort`]), and otherwise by [`crate::driver::Driver::configure`] once the
/// model switch completes.
pub(super) fn check_choice(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    modes: Option<&SessionModes>,
    model: Option<&str>,
    effort: Option<&str>,
    permission: Option<&str>,
) -> Result<(), InjectError> {
    if offered.is_empty() && modes.is_none() {
        return Ok(());
    }
    let model_option = option_for(offered, category::MODEL);
    let switching_model = match (model, model_option) {
        (Some(_), None) => {
            return Err(InjectError::message(format!("{} offers no model to choose", agent.name)));
        }
        (Some(wanted), Some(option)) => {
            if !option.accepts(wanted) {
                return Err(InjectError::message(format!(
                    "{} has no model \"{wanted}\"; it offers {}",
                    agent.name,
                    offered_values(option)
                )));
            }
            option.current_value.as_deref() != Some(wanted)
        }
        (None, _) => false,
    };
    if !switching_model {
        if let Some(wanted) = effort {
            match option_for(offered, category::THOUGHT_LEVEL) {
                None => return Err(InjectError::message(format!("{} offers no effort to choose", agent.name))),
                Some(option) if !option.accepts(wanted) => {
                    return Err(InjectError::message(format!(
                        "{} has no effort \"{wanted}\"{}; it offers {}",
                        agent.name,
                        for_model(model_option.and_then(|option| option.current_value.as_deref())),
                        offered_values(option)
                    )));
                }
                Some(_) => {}
            }
        }
    }
    if let Some(wanted) = permission {
        if let Some(option) = option_for(offered, category::MODE) {
            if !option.accepts(wanted) {
                return Err(InjectError::message(format!(
                    "{} has no permission mode \"{wanted}\"; it offers {}",
                    agent.name,
                    offered_values(option)
                )));
            }
        } else if let Some(modes) = modes {
            if !modes.accepts(wanted) {
                return Err(InjectError::message(format!(
                    "{} has no permission mode \"{wanted}\"; it offers {}",
                    agent.name,
                    offered_list(modes.available_modes.iter().map(|mode| mode.id.as_str()))
                )));
            }
        } else {
            return Err(InjectError::message(format!("{} offers no permission mode to choose", agent.name)));
        }
    }
    Ok(())
}

/// Refuse an effort the model a message switches to does not take, where the
/// agent publishes that model's own ladder ([`models::Ladders`]): checked
/// before anything starts rather than after the switch. A model the agent
/// publishes no ladder for is left to [`crate::driver::Driver::configure`].
pub(super) fn check_switched_effort(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    available_models: &[String],
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), InjectError> {
    let (Some(model), Some(effort)) = (model, effort) else {
        return Ok(());
    };
    let current = option_for(offered, category::MODEL).and_then(|option| option.current_value.as_deref());
    if current == Some(model) {
        return Ok(());
    }
    let ladder = models::Ladders::new(offered, available_models, |_| true).of(model);
    if !ladder.own || ladder.efforts.iter().any(|rung| rung == effort) {
        return Ok(());
    }
    Err(InjectError::message(no_effort(&agent.name, effort, model, &ladder.efforts)))
}

/// The refusal of `effort` on `model`, which takes `efforts`.
pub(super) fn no_effort(name: &str, effort: &str, model: &str, efforts: &[String]) -> String {
    if efforts.is_empty() {
        format!("{name} has no effort \"{effort}\" for \"{model}\": that model takes no effort")
    } else {
        format!(
            "{name} has no effort \"{effort}\" for \"{model}\"; it offers {}",
            offered_list(efforts.iter().map(String::as_str))
        )
    }
}

/// What `option` may be set to, as a refusal names it.
pub(super) fn offered_values(option: &ConfigOption) -> String {
    offered_list(option.values().into_iter().map(|value| value.value.as_str()))
}

/// `values`, as a refusal names them: quoted, in the order offered.
fn offered_list<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let quoted: Vec<String> = values.into_iter().map(|value| format!("\"{value}\"")).collect();
    if quoted.is_empty() {
        "nothing".to_string()
    } else {
        quoted.join(", ")
    }
}

/// ` for "<model>"`, when the model is known.
fn for_model(model: Option<&str>) -> String {
    model.map(|model| format!(" for \"{model}\"")).unwrap_or_default()
}

/// Validate `(model, effort, permission)` against what `agent` offers,
/// including per-model effort ladders ([`check_switched_effort`]) and the
/// `known && empty` refusal when a probe proved the agent offers nothing.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_pick_values(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    available_models: &[String],
    modes: Option<&SessionModes>,
    known: bool,
    model: Option<&str>,
    effort: Option<&str>,
    permission: Option<&str>,
) -> Result<(), InjectError> {
    check_choice(agent, offered, modes, model, effort, permission)
        .and_then(|()| {
            if !known || !offered.is_empty() || modes.is_some() {
                return Ok(());
            }
            let what = match (model, effort, permission) {
                (Some(_), _, _) => "model",
                (None, Some(_), _) => "effort",
                (None, None, Some(_)) => "permission mode",
                (None, None, None) => return Ok(()),
            };
            Err(InjectError::message(format!("{} offers no {what} to choose", agent.name)))
        })
        .and_then(|()| check_switched_effort(agent, offered, available_models, model, effort))
}

/// Whether `picks` carries any setting that a cold reopen would need the
/// agent's offered options to validate before sending.
pub(super) fn has_cold_picks(picks: &droppen_provider::Picks, chat: bool) -> bool {
    fn non_empty(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }
    let has_model = non_empty(&picks.model).is_some();
    let has_effort = non_empty(&picks.effort).is_some();
    let has_mode = !chat && non_empty(&picks.permission).is_some();
    has_model || has_effort || has_mode
}

/// Fill settings left open on a cold ACP reopen from the session's persisted
/// picks, validating every candidate against the target model's own ladder
/// ([`check_choice`] + [`check_switched_effort`], never clamping).
///
/// Restores explicitly persisted dangerous modes (such as `yolo`, when
/// advertised by the agent). Any stored pick that can no longer be applied is
/// skipped and returned as a user-visible notice for the session transcript (#770 N7).
/// Outcome of applying stored composer picks to a cold ACP reopen (N6).
#[derive(Debug, Default)]
pub(super) struct ColdPickOutcome {
    pub(super) notices: Vec<String>,
    pub(super) skipped_model: bool,
    pub(super) skipped_effort: bool,
    pub(super) skipped_permission: bool,
}

impl ColdPickOutcome {
    /// The stored picks it skipped, each as `picks` read it: what is cleared
    /// once the session is open, if it is still stored as it was then.
    pub(super) fn stale(&self, picks: &droppen_provider::Picks) -> droppen_provider::StalePicks {
        droppen_provider::StalePicks {
            model: picks.model.clone().filter(|_| self.skipped_model),
            effort: picks.effort.clone().filter(|_| self.skipped_effort),
            permission: picks.permission.clone().filter(|_| self.skipped_permission),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_cold_picks(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    available_models: &[String],
    modes: Option<&SessionModes>,
    known: bool,
    picks: &droppen_provider::Picks,
    chat: bool,
    message: &mut Message,
) -> ColdPickOutcome {
    fn pick(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|value| !value.is_empty())
    }
    let safe_label = |value: &str| -> String {
        let stripped = agent.without_values(value);
        if stripped != value || value.chars().count() > crate::agents::MAX_AGENT_WORD {
            "[redacted]".to_string()
        } else {
            value.to_string()
        }
    };
    let mut outcome = ColdPickOutcome::default();
    if message.model.is_none() {
        if let Some(model) = pick(&picks.model) {
            match check_pick_values(agent, offered, available_models, modes, known, Some(model), None, None) {
                Ok(()) => message.model = Some(model.to_owned()),
                Err(reason) => {
                    let label = safe_label(model);
                    tracing::warn!(
                        agent = %agent.id,
                        model = %label,
                        %reason,
                        "skipping stored ACP model on cold resume because the agent no longer advertises it"
                    );
                    outcome.skipped_model = true;
                    outcome.notices.push(format!(
                        "Skipped saved model \"{label}\" on resume because {} no longer offers it.",
                        agent.name
                    ));
                }
            }
        }
    }
    if message.effort.is_none() {
        if let Some(effort) = pick(&picks.effort) {
            match check_pick_values(
                agent,
                offered,
                available_models,
                modes,
                known,
                message.model.as_deref(),
                Some(effort),
                None,
            ) {
                Ok(()) => message.effort = Some(effort.to_owned()),
                Err(reason) => {
                    let label = safe_label(effort);
                    tracing::warn!(
                        agent = %agent.id,
                        effort = %label,
                        model = ?message.model,
                        %reason,
                        "skipping stored ACP effort on cold resume because it is invalid for the target model"
                    );
                    outcome.skipped_effort = true;
                    outcome.notices.push(format!(
                        "Skipped saved effort \"{label}\" on resume because {} does not support it for the active model.",
                        agent.name
                    ));
                }
            }
        }
    }
    if !chat && message.permission.is_none() {
        if let Some(permission) = pick(&picks.permission) {
            match check_pick_values(agent, offered, available_models, modes, known, None, None, Some(permission)) {
                Ok(()) => message.permission = Some(permission.to_owned()),
                Err(reason) => {
                    let label = safe_label(permission);
                    tracing::warn!(
                        agent = %agent.id,
                        permission = %label,
                        %reason,
                        "skipping stored ACP permission on cold resume because the agent no longer advertises it"
                    );
                    outcome.skipped_permission = true;
                    outcome.notices.push(format!(
                        "Skipped saved permission mode \"{label}\" on resume because {} no longer offers it.",
                        agent.name
                    ));
                }
            }
        }
    }
    outcome
}

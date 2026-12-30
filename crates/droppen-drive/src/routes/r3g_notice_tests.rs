use super::prefs::notice_cleared_by_choice;
use crate::composer_prefs::ComposerChoice;

#[test]
fn saving_composer_choice_clears_only_matching_setting_notices() {
    let model_notice = "Skipped saved model \"old\" on resume because Gemini no longer offers it.";
    let effort_notice = "Skipped saved effort \"xhigh\" on resume because Codex does not support it for the active model.";
    let perm_notice = "Skipped saved permission mode \"yolo\" on resume because Antigravity no longer offers it.";
    let dangerous_refusal_notice = "Skipped saved permission mode \"removed-mode\" because Claude Code no longer offers it. The running session is still in dangerous mode \"bypassPermissions\", so messages without an explicit permission mode are refused until you pick a supported mode.";
    let turbo_notice = "Skipped saved Turbo mode on resume because Plain does not support Turbo.";
    let unverified_notice = "Could not verify saved settings for Fake on resume; starting with the agent's defaults.";
    let ceiling_notice = "Stopped idle agent after waiting 30 minutes for startup child processes (pid 42: node).";

    let only_model = ComposerChoice {
        model: Some("gpt-5".to_string()).into(),
        ..ComposerChoice::default()
    };
    assert!(notice_cleared_by_choice(model_notice, &only_model));
    assert!(notice_cleared_by_choice(unverified_notice, &only_model));
    assert!(!notice_cleared_by_choice(effort_notice, &only_model));
    assert!(!notice_cleared_by_choice(perm_notice, &only_model));
    assert!(!notice_cleared_by_choice(dangerous_refusal_notice, &only_model));
    assert!(!notice_cleared_by_choice(turbo_notice, &only_model));
    assert!(!notice_cleared_by_choice(ceiling_notice, &only_model));

    let only_perm = ComposerChoice {
        permission: Some("plan".to_string()).into(),
        ..ComposerChoice::default()
    };
    assert!(notice_cleared_by_choice(perm_notice, &only_perm));
    assert!(notice_cleared_by_choice(dangerous_refusal_notice, &only_perm));
    assert!(notice_cleared_by_choice(turbo_notice, &only_perm));
    assert!(notice_cleared_by_choice(unverified_notice, &only_perm));
    assert!(!notice_cleared_by_choice(model_notice, &only_perm));
    assert!(!notice_cleared_by_choice(effort_notice, &only_perm));
    assert!(!notice_cleared_by_choice(ceiling_notice, &only_perm));

    let empty = ComposerChoice::default();
    assert!(!notice_cleared_by_choice(model_notice, &empty));
    assert!(!notice_cleared_by_choice(unverified_notice, &empty));
    assert!(!notice_cleared_by_choice(ceiling_notice, &empty));
}

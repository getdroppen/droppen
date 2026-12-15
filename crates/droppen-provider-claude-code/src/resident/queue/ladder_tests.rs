use super::delivery::parse_slash_model;
use super::*;

#[test]
fn ladder_doubles_per_rung_and_respects_provisional_settle() {
    let step = Duration::from_secs(1);
    let settle = Duration::from_secs(2);
    assert_eq!(ladder_wait(step, settle, 1, false), Duration::from_secs(1));
    assert_eq!(ladder_wait(step, settle, 2, false), Duration::from_secs(2));
    assert_eq!(ladder_wait(step, settle, 3, false), Duration::from_secs(4));
    assert_eq!(
        ladder_wait(step, settle, 1, true),
        Duration::from_secs(3),
        "provisional turn waits past steer_settle before signalling"
    );
}

#[test]
fn parse_slash_model_accepts_only_standalone_valid_model_commands() {
    assert_eq!(parse_slash_model("/model haiku").as_deref(), Some("haiku"));
    assert_eq!(
        parse_slash_model("  /model   claude-sonnet-4-6[1m]\n").as_deref(),
        Some("claude-sonnet-4-6[1m]")
    );
    assert_eq!(parse_slash_model("/model"), None);
    assert_eq!(parse_slash_model("/model   "), None);
    assert_eq!(parse_slash_model("/models haiku"), None);
    assert_eq!(parse_slash_model("/model haiku please"), None);
    assert_eq!(parse_slash_model("/model --bad-flag"), None);
    assert_eq!(parse_slash_model("please run /model haiku"), None);
}

//! Antigravity's quota banner: classified as the limit it is, and told apart
//! from an answer that only quotes it.

use droppen_accounts::rest;
use droppen_sessions::account::LimitClass;

use super::{classify_agy_error, quota_banner, BANNER_MAX_CHARS};

/// What agy 1.5 ends a turn with once an account's quota is spent.
const BANNER: &str = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 115h46m36s.\n";

const H: i64 = 3_600_000;

fn within_a_second(at: Option<i64>, expected: i64) -> bool {
    at.is_some_and(|at| (at - expected).abs() < 2_000)
}

#[test]
fn the_banner_is_a_quota_limit_a_reset_past_five_hours_is_weekly() {
    let now = rest::now_ms();
    let verdict = classify_agy_error(BANNER, Some("gemini-4-neon-high")).expect("a limit");
    assert_eq!(verdict.class, LimitClass::Weekly, "115 hours out is no five-hour window");
    assert_eq!(verdict.scope, "gemini", "the running model's family");
    assert!(
        within_a_second(verdict.until_ms, now + 115 * H + 46 * 60_000 + 36_000),
        "{:?}",
        verdict.until_ms
    );

    let soon = classify_agy_error("⚠ Individual quota reached. Resets in 2h5m.", Some("gemini-4-neon-high")).expect("a limit");
    assert_eq!(soon.class, LimitClass::Session, "within five hours it may well be the five-hour one");
    assert!(within_a_second(soon.until_ms, now + 2 * H + 5 * 60_000));

    let third = classify_agy_error("third-party quota reached", Some("gemini-4-neon-high")).expect("a limit");
    assert_eq!((third.class, third.scope.as_str()), (LimitClass::Session, "3p"), "named, it is that pool");
    assert_eq!(third.until_ms, None);

    let named = classify_agy_error("You've reached your Gemini quota limit. Resets in 3h.", None).expect("a limit");
    assert_eq!((named.class, named.scope.as_str()), (LimitClass::Session, "gemini"));
    let bare = classify_agy_error("Model quota exhausted", Some("claude-opus-5-5")).expect("a limit");
    assert_eq!((bare.class, bare.scope.as_str()), (LimitClass::Session, "3p"));
    assert!(droppen_accounts::rotation::rotates_on(verdict.class) && droppen_accounts::rotation::rotates_on(bare.class));
}

/// A reset five hours out, or a few minutes past, as the CLI counts it from
/// a moment ago, is the five-hour window's; one further out is weekly.
#[test]
fn a_reset_at_five_hours_is_the_five_hour_window() {
    let class = |reset: &str| {
        classify_agy_error(&format!("⚠ Individual quota reached. Resets in {reset}."), Some("gemini-4-neon-high"))
            .expect("a limit")
            .class
    };
    assert_eq!(class("4h59m59s"), LimitClass::Session);
    assert_eq!(class("5h0m0s"), LimitClass::Session);
    assert_eq!(class("5h4m"), LimitClass::Session, "within the slack");
    assert_eq!(class("5h6m"), LimitClass::Weekly);
    assert_eq!(class("115h46m36s"), LimitClass::Weekly);
}

#[test]
fn the_banner_alone_is_a_marked_refusal() {
    let banner = quota_banner(BANNER, Some("gemini-4-neon-high")).expect("the banner");
    assert!(banner.marked, "the warning sign and the reset are the CLI's");
    assert_eq!(banner.verdict.class, LimitClass::Weekly);

    let no_sign = quota_banner("Individual quota reached. Resets in 4h.", None).expect("the banner");
    assert!(no_sign.marked, "a reset time is the CLI's");
    let no_reset = quota_banner("⚠ You've reached your quota limit.", None).expect("the banner");
    assert!(no_reset.marked, "the warning sign is the CLI's");

    // The CLI's sentence with neither mark: only the account's own reading
    // can say whether it is one.
    let bare = quota_banner("Individual quota reached.", None).expect("banner-shaped");
    assert!(!bare.marked);
}

/// An answer that talks about the banner is the model's own: longer than any
/// banner, or not starting with it, or not about a spent quota at all.
#[test]
fn an_answer_that_quotes_the_banner_is_no_banner() {
    let long = format!(
        "The session stopped because agy printed {BANNER:?}; the account had run out. {}",
        "Here is what I found in the logs and what to do about it. ".repeat(6)
    );
    assert!(long.chars().count() > BANNER_MAX_CHARS);
    assert_eq!(quota_banner(&long, None), None, "too long");
    let led = "The CLI said: ⚠ Individual quota reached. Resets in 115h46m36s.";
    assert_eq!(quota_banner(led, None), None, "not where it starts");
    let padded = format!("{}{}", BANNER.trim(), " and more".repeat(30));
    assert!(padded.chars().count() > BANNER_MAX_CHARS);
    assert_eq!(quota_banner(&padded, None), None, "the banner then more");
    for text in [
        "",
        "   ",
        "Individual quota details are on the usage page.",
        "You've reached your goal: the tests pass.",
        "Quota reached is what the old CLI printed; this one says more.",
        "⚠ Prompt is too long: you've reached your context window quota limit.",
    ] {
        assert_eq!(quota_banner(text, None), None, "{text:?}");
    }
    // At the bound and past it, every sentence one the banner may say.
    let lead = "Individual quota reached. Resets in 1h. Upgrade ";
    let at_bound = format!("{lead}{}.", "x".repeat(BANNER_MAX_CHARS - lead.len() - 1));
    assert_eq!(at_bound.chars().count(), BANNER_MAX_CHARS);
    assert!(quota_banner(&at_bound, None).is_some(), "{} chars", at_bound.chars().count());
    assert_eq!(quota_banner(&format!("x{at_bound}"), None), None);
    assert_eq!(
        quota_banner(&format!("{lead}x{}.", "x".repeat(BANNER_MAX_CHARS - lead.len() - 1)), None),
        None
    );
}

/// The CLI's other ways of saying a quota ran out, and sentences that only
/// look like them.
#[test]
fn every_way_the_cli_says_it_is_a_banner() {
    for (text, class, scope) in [
        ("You have reached your quota limit.", LimitClass::Session, "all"),
        ("⚠ You have reached your Gemini quota. Resets in 3h.", LimitClass::Session, "gemini"),
        ("You have exhausted your capacity on this model.", LimitClass::Session, "all"),
        ("⚠ You've exhausted your capacity.", LimitClass::Session, "all"),
        ("⚠ Quota reached. Resets in 2h.", LimitClass::Session, "all"),
        ("Weekly quota reached. Resets in 3d.", LimitClass::Weekly, "all"),
        ("⚠ Gemini 3 Pro quota exhausted. Try again later.", LimitClass::Session, "gemini"),
    ] {
        let banner = quota_banner(text, None).unwrap_or_else(|| panic!("a banner: {text:?}"));
        assert_eq!((banner.verdict.class, banner.verdict.scope.as_str()), (class, scope), "{text:?}");
    }
    for text in [
        "You have reached your goal.",
        "You have reached your quota of three questions, so here is the last answer.",
        "You have exhausted your patience.",
        "Four big named words quota reached.",
        "You've reached your shared team gemini pro quota limit.",
    ] {
        assert_eq!(quota_banner(text, None), None, "{text:?}");
    }
}

/// The banner said, then explained: on the next line, on the same line in
/// another script, or as a sentence the CLI's banner never runs to.
#[test]
fn the_banner_then_an_explanation_is_no_banner() {
    let said = BANNER.trim();
    for text in [
        format!("{said}\nThat means this account's weekly quota is spent."),
        format!("{BANNER}\nThat means this account's weekly quota is spent.\n"),
        format!("{said} 这表示账号的周额度已用完。"),
        "⚠ Individual quota reached. Resets in 115h46m36s.这表示账号的周额度已用完。".to_string(),
        "⚠ Individual quota reached. Resets in 115h46m36s, which means the account is out until next week.".to_string(),
        "⚠ Individual quota reached. Please upgrade your subscription to increase your limits, or ask an admin for a bigger plan.".to_string(),
        "⚠ Individual quota reached. That is why the turn stopped.".to_string(),
        "⚠ Individual quota reached for this account, so the turn stopped.".to_string(),
        "⚠ Individual quota reached.. Resets in 2h.".to_string(),
    ] {
        assert_eq!(quota_banner(&text, None), None, "{text:?}");
    }

    // What the CLI says still is one: a trailing newline, a reset with a
    // fraction in it, the sentences it ends on.
    assert!(quota_banner(&format!("{BANNER}\n"), None).is_some());
    for text in [
        "⚠ Individual quota reached. Resets in 1.5s.",
        "Model quota exhausted. Try again later.",
        "⚠ Third-party quota reached. Please switch to a different model.",
        "⚠ You’ve reached your Gemini quota limit. Resets at 2:30am (Asia/Tokyo).",
    ] {
        assert!(quota_banner(text, None).is_some(), "{text:?}");
    }
}

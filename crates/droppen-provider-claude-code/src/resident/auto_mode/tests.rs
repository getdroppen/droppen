//! Every `result` here is as claude 2.1.354 wrote it to a model gateway of the
//! test's own, less the fields nothing reads, unless a case says otherwise.

use super::*;

const REFUSED_CALL: &str = r#""tool_name":"Bash","tool_use_id":"toolu_1","tool_input":{"command":"make","description":"Build"}"#;

/// A turn that ended as `ending` says after a call was refused with `mark`.
fn left(ending: &str, mark: &str) -> Unchecked {
    let line = format!(r#"{{"type":"result",{ending},"permission_denials":[{{{REFUSED_CALL}{mark}}}]}}"#);
    Unchecked::of(&serde_json::from_str(&line).expect("a line"))
}

const FAILED: &str = r#""subtype":"success","is_error":true,"api_error_status":null,"terminal_reason":"completed","result":"Understood, I did not run it. Nothing was changed.","errors":["Auto mode could not check some actions Claude tried, so they did not run: Bash. To run them, try again or use another permission mode. [auto_mode_unchecked]"]"#;
const FINISHED: &str = r#""subtype":"success","is_error":false,"api_error_status":null,"terminal_reason":"completed","result":"Understood, I did not run it. Nothing was changed.""#;

/// What a gateway answered the request for a check with made no difference: 200
/// with other words, 400, 403, 404, 429, 500 or a web page.
#[test]
fn a_refused_call_that_nothing_checked_is_known_by_its_mark() {
    assert_eq!(left(FAILED, r#","auto_mode_unchecked":"no_verdict""#), Unchecked::Cause);
    // Not seen, but claude's own notes on the field name it.
    assert_eq!(left(FAILED, r#","auto_mode_unchecked":"no_check_in_session""#), Unchecked::Cause);
}

/// After two calls that nothing checked, claude asks a person about the next
/// ones instead. One the person then denied stands beside them without a mark.
#[test]
fn one_marked_call_among_others_is_enough() {
    let line =
        format!(r#"{{"type":"result",{FAILED},"permission_denials":[{{{REFUSED_CALL},"auto_mode_unchecked":"no_verdict"}},{{{REFUSED_CALL}}}]}}"#);
    assert_eq!(Unchecked::of(&serde_json::from_str(&line).expect("a line")), Unchecked::Cause);
}

#[test]
fn a_call_that_was_checked_or_asked_about_is_another_matter() {
    // The check found it unsafe; and `dontAsk` mode, which checks nothing.
    assert_eq!(left(FINISHED, ""), Unchecked::Nothing);
    for mark in [
        // Outside `auto` mode, by claude's own notes.
        r#","auto_mode_unchecked":"nobody_to_ask""#,
        r#","auto_mode_unchecked":"a_reason_of_a_later_version""#,
        r#","auto_mode_unchecked":null"#,
        r#","auto_mode_unchecked":true"#,
        "",
    ] {
        assert_eq!(left(FAILED, mark), Unchecked::Nothing, "{mark}");
    }
}

/// The turn went on after the refusal and broke off on something else: what it
/// failed on, with the refusal beside it.
#[test]
fn a_turn_that_broke_off_after_the_refusal_failed_on_that() {
    let mark = r#","auto_mode_unchecked":"no_verdict""#;
    for ending in [
        r#""subtype":"success","is_error":true,"api_error_status":429,"terminal_reason":"api_error","result":"API Error: Request rejected (429) · Too many requests""#,
        r#""subtype":"success","is_error":true,"api_error_status":400,"terminal_reason":"api_error","result":"API Error: 400 messages: too many""#,
        // Not seen: a limit on turns, and a claude that gives no reason.
        r#""subtype":"error_max_turns","is_error":true,"terminal_reason":"max_turns""#,
        r#""subtype":"success","is_error":true,"result":"Understood.""#,
    ] {
        assert_eq!(left(ending, mark), Unchecked::Beside, "{ending}");
        // As from an older claude, and as after a call that was checked.
        assert_eq!(left(ending, ""), Unchecked::Nothing, "{ending}");
    }
}

/// A turn that came through after all has nothing to report, whatever went
/// unchecked on the way.
#[test]
fn a_turn_that_did_not_fail_has_nothing_to_say() {
    assert_eq!(left(FINISHED, r#","auto_mode_unchecked":"no_verdict""#), Unchecked::Nothing);
}

/// An answer may well be about this very failure, and so may the text of a
/// turn that failed on something else.
#[test]
fn words_alone_say_nothing() {
    let quote = "Auto mode is unavailable: that is the message people see when a gateway does not answer the safety check.";
    for text in [quote, UNCHECKED, "[auto_mode_unchecked]"] {
        for is_error in [false, true] {
            let line = serde_json::json!({
                "type": "result", "subtype": "success", "is_error": is_error, "api_error_status": null,
                "terminal_reason": "completed", "result": text, "permission_denials": [], "errors": [text],
            });
            assert_eq!(Unchecked::of(&line), Unchecked::Nothing, "{line}");
        }
    }
}

/// A status receipt cuts an error at 200 characters, and the last words say
/// what to do.
#[test]
fn the_message_fits_a_status_receipt() {
    assert!(UNCHECKED.chars().count() <= 200, "{}", UNCHECKED.chars().count());
}

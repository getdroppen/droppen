//! [`super::first_stuck_notice`]: a session is told once per crossing.

use super::first_stuck_notice;

#[test]
fn a_session_is_told_once_per_crossing() {
    let session = "stuck-tests-session-a";
    assert!(first_stuck_notice(session, "acct-a weekly 1000"), "the first time");
    assert!(
        !first_stuck_notice(session, "acct-a weekly 1000"),
        "the same crossing again: a quiet point, a new process"
    );
    assert!(first_stuck_notice(session, "acct-a 5h 2000"), "another window running out");
    assert!(!first_stuck_notice(session, "acct-a 5h 2000"));
    assert!(
        first_stuck_notice(session, "acct-a weekly 1000"),
        "back to the first: it changed in between"
    );
    assert!(
        first_stuck_notice("stuck-tests-session-b", "acct-a weekly 1000"),
        "another session on the same account is told too"
    );
}

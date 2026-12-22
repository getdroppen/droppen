use super::*;

/// The same failure reads the same the next time, whatever number is in it that
/// is another one each time; one that says something else does not.
#[test]
fn the_same_failure_reads_the_same_the_next_time() {
    for (one, other) in [
        ("claude (pid 40213) went away", "claude (pid 40977) went away"),
        ("2026-12-22T09:00:00.123Z ERROR no login", "2026-12-23T09:00:05.007Z ERROR no login"),
        ("at 09:00:01: refused", "at 10:30:59: refused"),
        (
            "session 6f1c9b1e-8d1f-4f0c-9a53-0c1f7f0f8c11 is gone",
            "session 0a4e1d55-51c3-4b7f-8f2e-53a1b0f1d9aa is gone",
        ),
        ("cannot read /tmp/run-10233/out", "cannot read /tmp/run-99120/out"),
    ] {
        assert_eq!(gist(one), gist(other));
    }
    for (one, other) in [
        ("API error 401", "API error 529"),
        ("status:401", "status:500"),
        ("exit code 1", "exit code 2"),
        ("the working directory is gone: /srv/a", "the working directory is gone: /srv/b"),
        ("the session claude/a is archived", "the session claude/b is archived"),
    ] {
        assert_ne!(gist(one), gist(other));
        assert_eq!(gist(one), one, "kept as it is");
    }
    assert_eq!(gist(""), "");
    assert_eq!(gist(&"é ".repeat(1_000)).chars().count(), MAX_GIST, "no more is kept with the schedule");
}

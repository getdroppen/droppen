//! Unit tests for the desktop shell's server environment, login hand-off,
//! and recovery rules.

use super::*;

fn inherited_with_test_hub() -> Vec<(String, String)> {
    vec![
        ("HOME".into(), "/Users/ada".into()),
        ("DROPPEN_DESKTOP_TEST_HUB".into(), "http://127.0.0.1:53139".into()),
        ("DROPPEN_HUB_DEFAULT".into(), "https://elsewhere.example".into()),
    ]
}

fn value<'a>(env: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    env.iter().filter(|(n, _)| n == name).map(|(_, v)| v.as_str()).collect()
}

#[cfg(feature = "e2e")]
#[test]
fn an_end_to_end_build_signs_its_server_in_to_the_test_hub() {
    let env = server_env(&inherited_with_test_hub(), "/usr/bin:/bin", 18_700);
    // The test hub, and only it: an inherited DROPPEN_HUB_DEFAULT is scrubbed like every DROPPEN_*.
    assert_eq!(value(&env, "DROPPEN_HUB_DEFAULT"), ["http://127.0.0.1:53139"]);
    assert!(value(&env, "DROPPEN_DESKTOP_TEST_HUB").is_empty(), "the hook itself stays with the app");
    assert_eq!(value(&env, "HOME"), ["/Users/ada"]);
    let mut sorted = env.clone();
    sorted.sort();
    assert_eq!(env, sorted, "still in order");
    // No test hub: nothing added.
    let without = server_env(&[("HOME".into(), "/Users/ada".into())], "/usr/bin:/bin", 18_700);
    assert!(value(&without, "DROPPEN_HUB_DEFAULT").is_empty());
    assert_eq!(without, sidecar::server_env(vec![("HOME".into(), "/Users/ada".into())], "/usr/bin:/bin", 18_700));
}

#[cfg(not(feature = "e2e"))]
#[test]
fn a_release_build_gives_its_server_no_test_hub() {
    let inherited = inherited_with_test_hub();
    let env = server_env(&inherited, "/usr/bin:/bin", 18_700);
    assert!(value(&env, "DROPPEN_HUB_DEFAULT").is_empty(), "droppen.app, whatever the environment says");
    assert!(value(&env, "DROPPEN_DESKTOP_TEST_HUB").is_empty());
    assert_eq!(env, sidecar::server_env(inherited, "/usr/bin:/bin", 18_700), "exactly the sidecar's environment");
}

#[test]
fn a_restarted_server_is_logged_into_again_only_when_the_window_needs_it() {
    // Same port, a login, all well: the web app reconnects by itself.
    assert!(!needs_login(true, false, Some(51_000), 51_000));
    // The start had failed before the server came up healthy.
    assert!(needs_login(true, true, Some(51_000), 51_000));
    assert!(needs_login(false, true, None, 51_000));
    // Never logged in.
    assert!(needs_login(false, false, None, 51_000));
    // The server moved to another port: another origin to open.
    assert!(needs_login(true, false, Some(51_000), 52_000));
}

#[test]
fn windows_asking_at_once_are_answered_by_one_login() {
    let asked = Instant::now();
    let later = asked + Duration::from_millis(50);
    // Nothing handed out yet, or only before this window asked: log in.
    assert!(!handed_off_since(None, asked));
    assert!(!handed_off_since(Some(asked - Duration::from_millis(1)), asked));
    // A login went to every window after it asked: it has one.
    assert!(handed_off_since(Some(later), asked));
}

#[test]
fn each_recovery_is_spent_once() {
    let mut budget = Budget::FULL;
    assert!(std::mem::replace(&mut budget.password_reset, false));
    assert!(!std::mem::replace(&mut budget.password_reset, false), "a second reset is refused");
    assert!(budget.lockout_restart, "the restart is a budget of its own");
}

#[test]
fn the_held_message_names_the_holder_when_it_can() {
    assert!(held_message(Some(4242)).contains("(pid 4242)"));
    assert!(!held_message(None).contains("pid"));
    assert!(held_message(None).contains(INSTANCE));
}

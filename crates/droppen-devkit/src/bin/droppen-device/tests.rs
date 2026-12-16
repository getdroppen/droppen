//! `droppen-device`'s own checks: what it takes from a command line before
//! anything is shown or opened.

use super::replaces_arg;

#[test]
fn replaces_is_checked_before_anything_is_shown() {
    assert_eq!(replaces_arg(&["offer"]), Ok(None));
    let named = replaces_arg(&["code", "--replaces", "d-7654zyxwvutsrqpo"]).unwrap();
    assert_eq!(named.as_ref().map(|r| r.as_str()), Some("d-7654zyxwvutsrqpo"));
    for id in ["d-7654zyxwvutsrqpo-xyz", "d-7654é"] {
        let refused = replaces_arg(&["offer", "--replaces", id]).unwrap_err();
        assert!(refused.starts_with("--replaces: "), "{id}: {refused}");
    }
}

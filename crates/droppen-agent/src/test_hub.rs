//! Shared async test polling helpers for `droppen-agent` unit tests.

use std::time::{Duration, Instant};

/// Poll `f` every 20 ms until it returns `true`, panicking after `within`.
pub(crate) async fn until_within(within: Duration, what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Poll `f` for up to 15 s until it returns `true`.
pub(crate) async fn until(what: &str, f: impl FnMut() -> bool) {
    until_within(Duration::from_secs(15), what, f).await;
}

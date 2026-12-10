//! Shared async clock-skew wait and JSON parsing helpers for the agent,
//! relays, and aggregator tasks.

use std::future::Future;
use std::time::Duration;

use droppen_proto::clock_skew::{format_skew_hint, skew_ms, ClockJumpDetector, ClockSkewBackoff, DualClock, JUMP_POLL_INTERVAL};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Why [`wait_clock_skew_for`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitOutcome {
    /// The full slow-backoff interval elapsed.
    Elapsed,
    /// A wall-vs-monotonic clock jump was detected and `backoff` was reset.
    ClockJumped,
    /// The caller's cancellation token fired.
    Cancelled,
    /// The caller's extra wake future completed.
    Woken,
}

/// Extract optional `server_time_ms` from a Hub or Relay JSON error object.
pub(crate) fn parse_server_time_ms(value: &Value) -> Option<u64> {
    value.get("server_time_ms").and_then(Value::as_u64)
}

/// Context for logging a `clock_skew` refusal before entering slow backoff.
pub(crate) struct SkewRefusal<'a> {
    pub(crate) role: &'a str,
    pub(crate) local_ms: u64,
    pub(crate) server_time_ms: Option<u64>,
    pub(crate) message: &'a str,
}

/// Log a `clock_skew` refusal with offset & NTP guidance, re-anchor `detector`,
/// and sleep for the next slow-backoff interval (interrupted immediately by a
/// clock jump or `cancel`).
pub(crate) async fn wait_after_clock_skew<C: DualClock>(
    refusal: SkewRefusal<'_>,
    backoff: &mut ClockSkewBackoff,
    detector: &mut ClockJumpDetector<C>,
    cancel: &CancellationToken,
) -> WaitOutcome {
    wait_after_clock_skew_until(refusal, backoff, detector, cancel, std::future::pending(), || false).await
}

/// Like [`wait_after_clock_skew`], but also wakes (returning [`WaitOutcome::Woken`]
/// without resetting `backoff`) if `extra` completes or `should_wake()` returns
/// `true` on any [`JUMP_POLL_INTERVAL`] (10 s) tick.
pub(crate) async fn wait_after_clock_skew_until<C, F, W>(
    refusal: SkewRefusal<'_>,
    backoff: &mut ClockSkewBackoff,
    detector: &mut ClockJumpDetector<C>,
    cancel: &CancellationToken,
    extra: F,
    should_wake: W,
) -> WaitOutcome
where
    C: DualClock,
    F: Future<Output = ()>,
    W: FnMut() -> bool,
{
    let wait = backoff.next_delay();
    let hint = format_skew_hint(refusal.local_ms, refusal.server_time_ms);
    tracing::warn!(
        role = refusal.role,
        local_ms = refusal.local_ms,
        server_time_ms = ?refusal.server_time_ms,
        skew_ms = ?refusal.server_time_ms.map(|s| skew_ms(refusal.local_ms, s)),
        ?wait,
        message = %refusal.message,
        "{} sign-in refused due to clock skew: {hint}",
        refusal.role,
    );
    detector.reanchor();
    let outcome = wait_clock_skew_for(wait, backoff, detector, cancel, extra, should_wake).await;
    if outcome == WaitOutcome::ClockJumped {
        tracing::info!(
            role = refusal.role,
            "system clock jump detected during clock-skew backoff; retrying immediately"
        );
    }
    outcome
}

/// Wait `wait` during clock-skew slow backoff, polling `detector` every
/// [`JUMP_POLL_INTERVAL`] (10 s) so a system clock adjustment interrupts the
/// sleep immediately and resets `backoff`, and `should_wake()` can end the
/// wait without resetting `backoff`.
pub(crate) async fn wait_clock_skew_for<C, F, W>(
    wait: Duration,
    backoff: &mut ClockSkewBackoff,
    detector: &mut ClockJumpDetector<C>,
    cancel: &CancellationToken,
    extra: F,
    mut should_wake: W,
) -> WaitOutcome
where
    C: DualClock,
    F: Future<Output = ()>,
    W: FnMut() -> bool,
{
    if should_wake() {
        return WaitOutcome::Woken;
    }
    let start = tokio::time::Instant::now();
    let deadline = start + wait;
    let mut poll = tokio::time::interval_at(start + JUMP_POLL_INTERVAL, JUMP_POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::pin!(extra);
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => return WaitOutcome::Elapsed,
            _ = poll.tick() => {
                if detector.check() {
                    backoff.reset();
                    return WaitOutcome::ClockJumped;
                }
                if should_wake() {
                    return WaitOutcome::Woken;
                }
            }
            () = cancel.cancelled() => return WaitOutcome::Cancelled,
            () = &mut extra => return WaitOutcome::Woken,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use super::*;

    struct FakeClock {
        wall: AtomicU64,
        mono: AtomicU64,
    }

    impl FakeClock {
        fn new(wall: u64, mono: u64) -> Arc<Self> {
            Arc::new(Self {
                wall: AtomicU64::new(wall),
                mono: AtomicU64::new(mono),
            })
        }

        fn set(&self, wall: u64, mono: u64) {
            self.wall.store(wall, Ordering::SeqCst);
            self.mono.store(mono, Ordering::SeqCst);
        }
    }

    impl DualClock for FakeClock {
        fn wall_ms(&self) -> u64 {
            self.wall.load(Ordering::SeqCst)
        }

        fn mono_ms(&self) -> u64 {
            self.mono.load(Ordering::SeqCst)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn clock_jump_interrupts_wait_and_resets_backoff() {
        let clock = FakeClock::new(1_700_000_000_000, 10_000);
        let mut detector = ClockJumpDetector::with_clock(clock.clone());
        let mut backoff = ClockSkewBackoff::new();
        let _ = backoff.next_with_unit(1.0);
        let _ = backoff.next_with_unit(1.0);
        assert_eq!(backoff.step(), 2);

        let cancel = CancellationToken::new();
        let clock_for_jump = clock.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            // Wall clock steps back 2 minutes while monotonic advances 5 s.
            clock_for_jump.set(1_700_000_000_000 - 120_000, 15_000);
        });

        let start = tokio::time::Instant::now();
        let outcome = wait_clock_skew_for(
            Duration::from_secs(600),
            &mut backoff,
            &mut detector,
            &cancel,
            std::future::pending(),
            || false,
        )
        .await;
        assert_eq!(outcome, WaitOutcome::ClockJumped);
        assert_eq!(backoff.step(), 0, "backoff must reset on clock jump");
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "must wake well before 600s wait: {:?}",
            start.elapsed()
        );
    }
}

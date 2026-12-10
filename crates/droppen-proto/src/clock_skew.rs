//! Sans-IO clock-skew backoff, offset formatting, and dual-clock jump detection.
//!
//! When a Hub or Relay refuses a signed request with `code: "clock_skew"`,
//! retrying on the normal sub-second reconnect loop wastes resources until the
//! host's system clock is corrected. This module provides:
//!
//! - [`ClockSkewBackoff`]: a dedicated slow schedule (`30s -> 60s -> 120s ->
//!   300s -> 600s`) with equal jitter `[0.5 * cap, cap]`.
//! - [`DualClock`] and [`ClockJumpDetector`]: detects wall-clock adjustments
//!   (NTP step, manual change, or OS sleep/wake drift) by comparing elapsed
//!   wall-clock time against elapsed monotonic time and triggering when
//!   `|Δwall - Δmono| > 15_000 ms`, immediately re-anchoring to prevent
//!   duplicate triggers.
//! - [`skew_ms`] and [`format_skew_hint`]: overflow-safe signed offset
//!   calculation and operator-facing calibration guidance.

use std::sync::Arc;
use std::time::Duration;

use rand_core::{OsRng, RngCore};

/// Slow-backoff caps in ascending order (`30s -> 60s -> 120s -> 300s -> 600s`).
pub const BACKOFF_CAPS: [Duration; 5] = [
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(300),
    Duration::from_secs(600),
];

/// Minimum wall-vs-monotonic divergence (ms) that counts as a clock jump.
///
/// The comparison is strictly greater (`drift > JUMP_THRESHOLD_MS`).
pub const JUMP_THRESHOLD_MS: u64 = 15_000;

/// Recommended polling cadence for [`ClockJumpDetector`] during slow backoff.
pub const JUMP_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// Slow exponential-like backoff with equal jitter `[0.5 * cap, cap]`.
#[derive(Debug, Clone, Default)]
pub struct ClockSkewBackoff {
    step: usize,
}

impl ClockSkewBackoff {
    /// Start at the first backoff step (`30s` cap).
    pub fn new() -> Self {
        Self { step: 0 }
    }

    /// Reset back to the first backoff step.
    pub fn reset(&mut self) {
        self.step = 0;
    }

    /// Current step index (`0..BACKOFF_CAPS.len()`).
    pub fn step(&self) -> usize {
        self.step
    }

    /// Draw the next equal-jittered wait using [`OsRng`].
    pub fn next_delay(&mut self) -> Duration {
        let raw = OsRng.next_u64();
        let unit = ((raw >> 11) as f64) / ((1u64 << 53) as f64);
        self.next_with_unit(unit)
    }

    /// Deterministic equal-jittered wait for `unit` in `[0.0, 1.0]`.
    ///
    /// Returns a duration in `[0.5 * cap, cap]` and advances the schedule up
    /// to the final `600s` cap.
    pub fn next_with_unit(&mut self, unit: f64) -> Duration {
        let cap = BACKOFF_CAPS[self.step.min(BACKOFF_CAPS.len() - 1)];
        self.step = (self.step + 1).min(BACKOFF_CAPS.len() - 1);
        let u = if unit.is_nan() { 0.5 } else { unit.clamp(0.0, 1.0) };
        let cap_ms = cap.as_millis() as u64;
        let half_ms = cap_ms / 2;
        let span_ms = cap_ms - half_ms;
        let jitter_ms = ((span_ms as f64) * u).round() as u64;
        Duration::from_millis(half_ms + jitter_ms.min(span_ms))
    }
}

/// Signed clock offset `local_ms - server_ms` in milliseconds, saturated to `i64`.
///
/// Positive values mean the local clock is ahead of the server; negative values
/// mean the local clock is behind.
pub fn skew_ms(local_ms: u64, server_ms: u64) -> i64 {
    (i128::from(local_ms) - i128::from(server_ms)).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Format an unsigned millisecond duration as a compact human-readable span.
fn format_abs_span(abs_ms: u64) -> String {
    let total_secs = abs_ms.div_ceil(1_000);
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    let total_mins = total_secs / 60;
    let secs = total_secs % 60;
    if total_mins < 60 {
        return if secs == 0 {
            format!("{total_mins}m")
        } else {
            format!("{total_mins}m {secs}s")
        };
    }
    let total_hours = total_mins / 60;
    let mins = total_mins % 60;
    if total_hours < 24 {
        return if mins == 0 {
            format!("{total_hours}h")
        } else {
            format!("{total_hours}h {mins}m")
        };
    }
    let days = total_hours / 24;
    let hours = total_hours % 24;
    if hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {hours}h")
    }
}

/// Format an operator-facing clock-skew explanation and NTP sync hint.
pub fn format_skew_hint(local_ms: u64, server_ms: Option<u64>) -> String {
    match server_ms {
        Some(srv) => {
            let delta = skew_ms(local_ms, srv);
            if delta == 0 {
                format!(
                    "system clock out of sync (local_ms={local_ms}, server_time_ms={srv}); \
                     sync this device's system clock (for example by enabling automatic time / NTP)"
                )
            } else {
                let direction = if delta > 0 { "ahead of" } else { "behind" };
                let span = format_abs_span(delta.unsigned_abs());
                format!(
                    "system clock is {span} {direction} server time (offset {delta:+} ms; local_ms={local_ms}, server_time_ms={srv}); \
                     sync this device's system clock (for example by enabling automatic time / NTP)"
                )
            }
        }
        None => format!(
            "system clock is out of sync with the server (local_ms={local_ms}); \
             sync this device's system clock (for example by enabling automatic time / NTP)"
        ),
    }
}

/// A paired wall clock and monotonic clock, injectable for deterministic tests.
pub trait DualClock: Send + Sync {
    /// Current Unix wall-clock time in milliseconds.
    fn wall_ms(&self) -> u64;
    /// Current monotonic clock time in milliseconds.
    fn mono_ms(&self) -> u64;
}

impl<T: DualClock + ?Sized> DualClock for Arc<T> {
    fn wall_ms(&self) -> u64 {
        (**self).wall_ms()
    }

    fn mono_ms(&self) -> u64 {
        (**self).mono_ms()
    }
}

/// Production [`DualClock`] backed by [`crate::clock::now_ms`] and [`crate::clock::monotonic_us`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemDualClock;

impl DualClock for SystemDualClock {
    fn wall_ms(&self) -> u64 {
        crate::clock::now_ms()
    }

    fn mono_ms(&self) -> u64 {
        crate::clock::monotonic_us() / 1_000
    }
}

/// Detects significant wall-clock jumps relative to a monotonic clock.
#[derive(Debug, Clone)]
pub struct ClockJumpDetector<C: DualClock = SystemDualClock> {
    clock: C,
    wall0: u64,
    mono0: u64,
    threshold_ms: u64,
}

impl Default for ClockJumpDetector<SystemDualClock> {
    fn default() -> Self {
        Self::system()
    }
}

impl ClockJumpDetector<SystemDualClock> {
    /// Construct a detector anchored to [`SystemDualClock`].
    pub fn system() -> Self {
        Self::with_clock(SystemDualClock)
    }
}

impl<C: DualClock> ClockJumpDetector<C> {
    /// Construct a detector anchored to the current readings of `clock`.
    pub fn with_clock(clock: C) -> Self {
        let wall0 = clock.wall_ms();
        let mono0 = clock.mono_ms();
        Self {
            clock,
            wall0,
            mono0,
            threshold_ms: JUMP_THRESHOLD_MS,
        }
    }

    /// Re-anchor the detector to the clock's current `(wall_ms, mono_ms)` pair.
    pub fn reanchor(&mut self) {
        self.wall0 = self.clock.wall_ms();
        self.mono0 = self.clock.mono_ms();
    }

    /// Check whether `|(wall - wall0) - (mono - mono0)| > 15_000 ms`.
    ///
    /// When a jump is detected, the detector immediately re-anchors so
    /// subsequent calls do not re-trigger for the same adjustment.
    pub fn check(&mut self) -> bool {
        let wall = self.clock.wall_ms();
        let mono = self.clock.mono_ms();
        let d_wall = i128::from(wall) - i128::from(self.wall0);
        let d_mono = i128::from(mono) - i128::from(self.mono0);
        let drift = (d_wall - d_mono).unsigned_abs();
        if drift > u128::from(self.threshold_ms) {
            self.wall0 = wall;
            self.mono0 = mono;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct FakeDualClock {
        wall: AtomicU64,
        mono: AtomicU64,
    }

    impl FakeDualClock {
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

    impl DualClock for FakeDualClock {
        fn wall_ms(&self) -> u64 {
            self.wall.load(Ordering::SeqCst)
        }

        fn mono_ms(&self) -> u64 {
            self.mono.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn backoff_follows_five_caps_with_equal_jitter_and_resets() {
        let expected_caps_ms = [30_000u64, 60_000, 120_000, 300_000, 600_000, 600_000];

        // Minimum edge (unit = 0.0 -> 0.5 * cap)
        let mut lo = ClockSkewBackoff::new();
        for cap_ms in expected_caps_ms {
            assert_eq!(lo.next_with_unit(0.0), Duration::from_millis(cap_ms / 2));
        }

        // Maximum edge (unit = 1.0 -> cap)
        let mut hi = ClockSkewBackoff::new();
        for cap_ms in expected_caps_ms {
            assert_eq!(hi.next_with_unit(1.0), Duration::from_millis(cap_ms));
        }

        // Midpoint and reset
        let mut mid = ClockSkewBackoff::new();
        assert_eq!(mid.next_with_unit(0.5), Duration::from_millis(22_500));
        assert_eq!(mid.next_with_unit(0.5), Duration::from_millis(45_000));
        mid.reset();
        assert_eq!(mid.step(), 0);
        assert_eq!(mid.next_with_unit(0.0), Duration::from_millis(15_000));

        // OsRng path stays within [0.5 * cap, cap] across every step
        let mut rng_backoff = ClockSkewBackoff::new();
        for cap_ms in expected_caps_ms {
            let d = rng_backoff.next_delay();
            assert!(
                d >= Duration::from_millis(cap_ms / 2) && d <= Duration::from_millis(cap_ms),
                "delay {d:?} outside [{}, {}] ms",
                cap_ms / 2,
                cap_ms
            );
        }
    }

    #[test]
    fn jump_detector_handles_normal_elapsed_exact_boundary_forward_backward_and_reanchor() {
        let clock = FakeDualClock::new(1_700_000_000_000, 100_000);
        let mut det = ClockJumpDetector::with_clock(clock.clone());

        // Equal elapsed time on both clocks (even a large 1h advance) is NOT a jump.
        clock.set(1_700_003_600_000, 3_700_000);
        assert!(!det.check(), "equal wall & mono advance must not trigger");

        // Exactly +15_000 ms divergence is NOT a jump (strict `>`).
        clock.set(1_700_003_615_000, 3_700_000);
        assert!(!det.check(), "exact 15_000 ms forward drift must not trigger");

        // Exactly -15_000 ms divergence is NOT a jump (strict `>`).
        clock.set(1_700_003_585_000, 3_700_000);
        assert!(!det.check(), "exact 15_000 ms backward drift must not trigger");

        // +15_001 ms forward jump triggers and immediately reanchors.
        clock.set(1_700_003_615_001, 3_700_000);
        assert!(det.check(), "+15_001 ms forward drift must trigger");
        assert!(!det.check(), "reanchored immediately: second check must not re-trigger");

        // -15_001 ms backward jump (wall clock stepped backwards, e.g. NTP fixing fast clock) triggers and reanchors.
        clock.set(1_700_003_600_000, 3_700_000);
        assert!(det.check(), "-15_001 ms backward drift must trigger");
        assert!(!det.check(), "reanchored immediately after backward jump");

        // Explicit reanchor discards prior drift.
        clock.set(1_700_003_650_000, 3_700_000);
        det.reanchor();
        assert!(!det.check(), "explicit reanchor resets baseline");

        // Extreme u64 wall values (0 and u64::MAX) never overflow.
        let extreme = FakeDualClock::new(u64::MAX, 10);
        let mut det_extreme = ClockJumpDetector::with_clock(extreme.clone());
        extreme.set(0, 20);
        assert!(det_extreme.check());
        assert!(!det_extreme.check());
    }

    #[test]
    fn skew_ms_and_hint_formatting() {
        assert_eq!(skew_ms(1_000_000, 400_000), 600_000);
        assert_eq!(skew_ms(400_000, 1_000_000), -600_000);
        assert_eq!(skew_ms(u64::MAX, 0), i64::MAX);
        assert_eq!(skew_ms(0, u64::MAX), i64::MIN);

        let ahead = format_skew_hint(1_700_000_600_000, Some(1_700_000_000_000));
        assert!(ahead.contains("10m") && ahead.contains("ahead of") && ahead.contains("NTP"), "{ahead}");

        let behind = format_skew_hint(1_700_000_000_000, Some(1_700_000_125_000));
        assert!(
            behind.contains("2m 5s") && behind.contains("behind") && behind.contains("NTP"),
            "{behind}"
        );

        let unknown = format_skew_hint(1_700_000_000_000, None);
        assert!(unknown.contains("out of sync") && unknown.contains("NTP"), "{unknown}");
    }
}

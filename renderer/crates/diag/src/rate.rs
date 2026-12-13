//! Emission-rate policies, ported from the frozen C++ renderer.
//!
//! The oracle uses three numeric policies; they are the whole contract behind "don't flood
//! `dll-diag.log`" (`renderer/docs/PORTING-MANIFEST-support.md` §1):
//!
//! | Policy | Oracle call sites | Behaviour |
//! |---|---|---|
//! | [`RatePolicy::FirstThenEvery`] | `dx12_surface.cpp:1455-1462,1697-1705` (first 3, then every 600) and `:1212-1220` (first 3, then every 300) | `count <= first`, then every `every`th |
//! | [`RatePolicy::PowerOfTwoOrInterval`] | `dx12_device.cpp:567-577` (validation counts) | powers of two, plus at most one per interval |
//! | [`RatePolicy::AtMostEvery`] | `dx12_device.cpp:593-595` (30 s inventory) | at most one per interval |
//!
//! [`ChangeLog`] ports the "first always, then only on message change" failure pattern
//! (`dx12_surface.cpp:1197-1207,1666-1670`).
//!
//! All policies are deterministic when the caller passes `now` to [`RateLimiter::should_emit_at`],
//! which is what lets the unit tests exercise them without sleeping.

use std::time::{Duration, Instant};

/// How often a [`RateLimiter`] allows an emission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatePolicy {
    /// Emit the first `first` occurrences, then every `every`th. `every == 0` means
    /// "first occurrences only".
    FirstThenEvery { first: u32, every: u32 },
    /// Emit when the occurrence count is a power of two, or when `min_interval` has elapsed
    /// since the last emission. This is the validation unique-message counter rule.
    PowerOfTwoOrInterval { min_interval: Duration },
    /// Emit at most once per `interval` (the first call always emits).
    AtMostEvery { interval: Duration },
}

/// A small stateful rate limiter.
///
/// ```ignore
/// let mut limiter = RateLimiter::first_then_every(3, 600);
/// if limiter.should_emit() { /* write the line */ }
/// ```
#[derive(Debug, Clone)]
pub struct RateLimiter {
    policy: RatePolicy,
    hits: u64,
    last_emit: Option<Instant>,
}

impl RateLimiter {
    /// Emit the first `first` hits, then every `every`th hit.
    pub const fn first_then_every(first: u32, every: u32) -> Self {
        Self::with_policy(RatePolicy::FirstThenEvery { first, every })
    }

    /// Emit powers of two, and otherwise at most once per `min_interval`.
    pub const fn power_of_two_or_interval(min_interval: Duration) -> Self {
        Self::with_policy(RatePolicy::PowerOfTwoOrInterval { min_interval })
    }

    /// Emit at most once per `interval`; the first hit always emits.
    pub const fn at_most_every(interval: Duration) -> Self {
        Self::with_policy(RatePolicy::AtMostEvery { interval })
    }

    /// Build a limiter for an explicit policy.
    pub const fn with_policy(policy: RatePolicy) -> Self {
        Self {
            policy,
            hits: 0,
            last_emit: None,
        }
    }

    /// Record one hit and decide whether it should be emitted, using the wall clock.
    pub fn should_emit(&mut self) -> bool {
        self.should_emit_at(Instant::now())
    }

    /// Record one hit and decide whether it should be emitted at `now`.
    ///
    /// "Hit" means "an event occurred", not "a line was written"; the count increases on every
    /// call. This matches the C++ `++gFsrBlitPathSuccesses`-style counters.
    pub fn should_emit_at(&mut self, now: Instant) -> bool {
        self.hits += 1;
        let emit = match self.policy {
            RatePolicy::FirstThenEvery { first, every } => {
                if self.hits <= u64::from(first) {
                    true
                } else {
                    every > 0 && self.hits % u64::from(every) == 0
                }
            }
            RatePolicy::PowerOfTwoOrInterval { min_interval } => {
                self.hits.is_power_of_two()
                    || self
                        .last_emit
                        .is_some_and(|last| now.saturating_duration_since(last) >= min_interval)
            }
            RatePolicy::AtMostEvery { interval } => self
                .last_emit
                .is_none_or(|last| now.saturating_duration_since(last) >= interval),
        };
        if emit {
            self.last_emit = Some(now);
        }
        emit
    }

    /// Number of hits recorded so far.
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// The configured policy.
    pub fn policy(&self) -> RatePolicy {
        self.policy
    }
}

/// "First always, then only on message change" gate for failure lines.
///
/// The oracle keeps a `static std::string sLastLogged` and logs when `err != sLastLogged`
/// (`dx12_surface.cpp:1200-1206`, `:1664-1670`). The Rust version owns the string so two
/// different failure sites cannot share one latch by accident.
#[derive(Debug, Default, Clone)]
pub struct ChangeLog {
    last: Option<String>,
}

impl ChangeLog {
    /// New gate with no previous message.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return `true` the first time and whenever `message` differs from the last emitted one.
    pub fn changed(&mut self, message: &str) -> bool {
        if self.last.as_deref() == Some(message) {
            return false;
        }
        self.last = Some(message.to_owned());
        true
    }

    /// The last emitted message, if any.
    pub fn last(&self) -> Option<&str> {
        self.last.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn first_three_then_every_six_hundred() {
        let now = t0();
        let mut limiter = RateLimiter::first_then_every(3, 600);
        let mut emitted = Vec::new();
        for _ in 0..601 {
            if limiter.should_emit_at(now) {
                emitted.push(limiter.hits());
            }
        }
        assert_eq!(emitted, vec![1, 2, 3, 600]);
        assert_eq!(limiter.hits(), 601);
    }

    #[test]
    fn first_three_then_every_three_hundred_matches_present_path() {
        let now = t0();
        let mut limiter = RateLimiter::first_then_every(3, 300);
        let mut emitted = Vec::new();
        for _ in 0..300 {
            if limiter.should_emit_at(now) {
                emitted.push(limiter.hits());
            }
        }
        assert_eq!(emitted, vec![1, 2, 3, 300]);
    }

    #[test]
    fn zero_every_keeps_only_the_first_occurrences() {
        let now = t0();
        let mut limiter = RateLimiter::first_then_every(1, 0);
        assert!(limiter.should_emit_at(now));
        for _ in 0..10 {
            assert!(!limiter.should_emit_at(now));
        }
        assert_eq!(limiter.hits(), 11);
    }

    #[test]
    fn validation_counts_are_powers_of_two_plus_one_per_ten_seconds() {
        let start = t0();
        let ten = Duration::from_secs(10);
        let mut limiter = RateLimiter::power_of_two_or_interval(ten);
        let mut emitted = Vec::new();
        for _ in 0..8 {
            if limiter.should_emit_at(start) {
                emitted.push(limiter.hits());
            }
        }
        // 5, 6, 7 are not powers of two and less than 10 s have elapsed since the hit at 4.
        assert_eq!(emitted, vec![1, 2, 4, 8]);

        let later = start + Duration::from_secs(11);
        assert!(limiter.should_emit_at(later));
        assert_eq!(limiter.hits(), 9);
        // Immediately after the interval-triggered line, non-power hits 10..=15 are
        // suppressed; 16 is a power of two and therefore emitted.
        let mut emitted_after_interval = Vec::new();
        for _ in 0..7 {
            if limiter.should_emit_at(later) {
                emitted_after_interval.push(limiter.hits());
            }
        }
        assert_eq!(emitted_after_interval, vec![16]);
    }

    #[test]
    fn at_most_every_emits_first_then_waits_for_the_interval() {
        let start = t0();
        let mut limiter = RateLimiter::at_most_every(Duration::from_secs(5));
        assert!(limiter.should_emit_at(start));
        assert!(!limiter.should_emit_at(start + Duration::from_millis(4_999)));
        assert!(limiter.should_emit_at(start + Duration::from_secs(5)));
        assert!(!limiter.should_emit_at(start + Duration::from_secs(9)));
        assert!(limiter.should_emit_at(start + Duration::from_secs(10)));
    }

    #[test]
    fn change_log_logs_first_and_only_on_change() {
        let mut gate = ChangeLog::new();
        assert!(gate.changed("first failure"));
        assert!(!gate.changed("first failure"));
        assert!(gate.changed("second failure"));
        assert!(!gate.changed("second failure"));
        assert_eq!(gate.last(), Some("second failure"));
        // A recovered-then-failed-again sequence logs again.
        assert!(gate.changed(""));
        assert!(gate.changed("second failure"));
    }
}

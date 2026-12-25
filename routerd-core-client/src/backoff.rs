//! When to connect again.

use std::time::Duration;

/// First upper limit of the wait. It doubles with every attempt.
pub const FIRST_RETRY: Duration = Duration::from_secs(1);
/// Highest upper limit of the wait.
pub const MAX_RETRY: Duration = Duration::from_secs(60);
/// Wait after a refusal that a fast retry cannot fix, such as a wrong identity.
pub const REFUSED_RETRY: Duration = Duration::from_secs(15 * 60);
/// A session has to be ready for this long before the next wait starts small again.
pub const STABLE_SESSION: Duration = Duration::from_secs(60);

/// Exponential backoff with full jitter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Backoff {
    attempts: u32,
}

impl Backoff {
    /// Upper limit of the next wait.
    pub fn limit(&self) -> Duration {
        // 2^6 s is above the maximum already.
        FIRST_RETRY
            .saturating_mul(1 << self.attempts.min(6))
            .min(MAX_RETRY)
    }

    /// The next wait: a part of the limit chosen by `random`, which has to be uniform.
    pub fn next(&mut self, random: u32) -> Duration {
        let wait = self
            .limit()
            .mul_f64(f64::from(random) / f64::from(u32::MAX));
        self.attempts = self.attempts.saturating_add(1);
        wait
    }

    pub fn reset(&mut self) {
        self.attempts = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_doubles_up_to_a_minute() {
        let mut backoff = Backoff::default();
        let waits: Vec<u64> = (0..9).map(|_| backoff.next(u32::MAX).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(backoff.next(0), Duration::ZERO);
        backoff.reset();
        assert_eq!(backoff.limit(), FIRST_RETRY);
    }
}

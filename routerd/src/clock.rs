//! The boot-scoped clock.

use std::time::Duration;

use rustix::time::{clock_gettime, ClockId};

/// `CLOCK_BOOTTIME`. In contrast to [`Instant`](std::time::Instant) it goes on while the
/// host is suspended, so that a suspend does not make a confirm window longer.
pub fn boottime() -> Duration {
    // It is never negative.
    clock_gettime(ClockId::Boottime)
        .try_into()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_the_uptime_of_the_kernel() {
        let before = boottime();
        let text = std::fs::read_to_string("/proc/uptime").unwrap();
        let uptime: f64 = text.split_whitespace().next().unwrap().parse().unwrap();
        let after = boottime();
        // The file has two decimals.
        assert!(before.as_secs_f64() - 0.02 <= uptime && uptime <= after.as_secs_f64() + 0.02);
    }
}

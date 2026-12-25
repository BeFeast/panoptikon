//! The boot-scoped clock.

use std::fs;
use std::time::Duration;

use anyhow::{Context, Result};
use routerd_protocol::common::Uuid;
use rustix::time::{clock_gettime, ClockId};

/// `CLOCK_BOOTTIME`. In contrast to [`Instant`](std::time::Instant) it goes on while the
/// host is suspended, so that a suspend does not make a confirm window longer.
pub fn boottime() -> Duration {
    // It is never negative.
    clock_gettime(ClockId::Boottime)
        .try_into()
        .unwrap_or_default()
}

/// The ID that the kernel gave to this boot.
pub fn boot_id() -> Result<Uuid> {
    let text =
        fs::read_to_string("/proc/sys/kernel/random/boot_id").context("cannot read the boot ID")?;
    Uuid::new(text.trim()).context("the boot ID is malformed")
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

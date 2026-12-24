//! Linux capability self-check.
//!
//! Panoptikon Core has to work with an empty capability set (invariant I8 in
//! `docs/ADR-core-routerd-protocol.md`). This module reads what the process
//! actually holds, so startup can report it and the scanners can choose an
//! unprivileged method instead of failing on a raw socket.

use tracing::{info, warn};

/// Bit number of `CAP_NET_ADMIN` in the kernel capability masks.
pub const CAP_NET_ADMIN: u8 = 12;
/// Bit number of `CAP_NET_RAW` in the kernel capability masks.
pub const CAP_NET_RAW: u8 = 13;

/// Capability masks of a process, as reported by `/proc/<pid>/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// `CapEff`: what the kernel checks on a privileged operation.
    pub effective: u64,
    /// `CapPrm`: what the process could still raise into the effective set.
    pub permitted: u64,
}

impl Capabilities {
    /// Masks of the current process; `None` where `/proc` does not provide
    /// them (non-Linux hosts, a masked `/proc`).
    pub fn current() -> Option<Self> {
        parse_status(&std::fs::read_to_string("/proc/self/status").ok()?)
    }

    /// Whether `cap` (a bit number) is in the effective set.
    pub fn has(&self, cap: u8) -> bool {
        1u64.checked_shl(u32::from(cap))
            .is_some_and(|bit| self.effective & bit != 0)
    }

    /// True when the process holds nothing and cannot raise anything.
    pub fn is_empty(&self) -> bool {
        self.effective == 0 && self.permitted == 0
    }
}

/// Parse the `CapEff` and `CapPrm` lines of `/proc/<pid>/status`.
///
/// Returns `None` unless both are present and valid, so a malformed file is
/// never mistaken for an empty capability set.
pub fn parse_status(status: &str) -> Option<Capabilities> {
    let mask = |key: &str| {
        status.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name == key).then(|| u64::from_str_radix(value.trim(), 16).ok())?
        })
    };
    Some(Capabilities {
        effective: mask("CapEff")?,
        permitted: mask("CapPrm")?,
    })
}

/// Log the capability set once at startup. Diagnostic only, never fatal.
pub fn log_startup_diagnostic() {
    match Capabilities::current() {
        Some(caps) if caps.is_empty() => {
            info!("Running with an empty capability set; scanners use unprivileged methods");
        }
        Some(caps) => info!(
            cap_eff = %format_args!("{:016x}", caps.effective),
            cap_prm = %format_args!("{:016x}", caps.permitted),
            net_admin = caps.has(CAP_NET_ADMIN),
            net_raw = caps.has(CAP_NET_RAW),
            "Running with Linux capabilities; Panoptikon does not require any"
        ),
        None => warn!("Could not read the process capability set from /proc/self/status"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(eff: &str, prm: &str) -> String {
        format!(
            "Name:\tpanoptikon-serv\nUid:\t990\t990\t990\t990\n\
             CapInh:\t0000000000000000\nCapPrm:\t{prm}\nCapEff:\t{eff}\n\
             CapBnd:\t000001ffffffffff\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n"
        )
    }

    #[test]
    fn empty_set_has_nothing() {
        // CapBnd is full here: only CapEff and CapPrm may count.
        let caps = parse_status(&status("0000000000000000", "0000000000000000")).unwrap();
        assert!(caps.is_empty());
        assert!(!caps.has(CAP_NET_ADMIN));
        assert!(!caps.has(CAP_NET_RAW));
    }

    #[test]
    fn single_bits_are_told_apart() {
        let raw = parse_status(&status("0000000000002000", "0000000000002000")).unwrap();
        assert!(raw.has(CAP_NET_RAW));
        assert!(!raw.has(CAP_NET_ADMIN));

        let admin = parse_status(&status("0000000000001000", "0000000000001000")).unwrap();
        assert!(admin.has(CAP_NET_ADMIN));
        assert!(!admin.has(CAP_NET_RAW));
    }

    #[test]
    fn full_root_set_has_both() {
        let caps = parse_status(&status("000001ffffffffff", "000001ffffffffff")).unwrap();
        assert!(caps.has(CAP_NET_ADMIN) && caps.has(CAP_NET_RAW));
        assert!(!caps.is_empty());
    }

    #[test]
    fn permitted_only_is_not_empty_and_not_effective() {
        let caps = parse_status(&status("0000000000000000", "0000000000002000")).unwrap();
        assert!(!caps.is_empty());
        assert!(!caps.has(CAP_NET_RAW));
    }

    #[test]
    fn missing_or_malformed_masks_are_unknown_not_empty() {
        assert_eq!(parse_status(""), None);
        assert_eq!(parse_status("CapEff:\t0000000000000000\n"), None);
        assert_eq!(parse_status(&status("zz", "0000000000000000")), None);
        assert_eq!(parse_status(&status("", "0000000000000000")), None);
    }

    #[test]
    fn out_of_range_bit_is_not_held() {
        let caps = Capabilities {
            effective: u64::MAX,
            permitted: u64::MAX,
        };
        assert!(!caps.has(64));
    }
}

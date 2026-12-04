//! Runtime DHCP names (`dhcp-names rebuild|settle`): unbound records for the
//! active dynamic leases, regenerated from dnsmasq's lease file.
//!
//! The policy (domain, configured names and addresses, PTR owners) is read
//! from the *active* `dhcp-event` hook, whatever version rendered it, so a
//! rollback to an older generation rebuilds with that generation's rules.
//! The runtime file lives outside the generations.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

/// Hook whose variables carry the policy.
pub const HOOK: &str = "usr/local/lib/panoptikon-gw/dhcp-event";
/// Marker: the runtime file changed but unbound has not reloaded it yet.
pub const RELOAD_PENDING: &str = "var/lib/panoptikon-gw/dhcp-reload-pending";
/// Follow-up counter for the coalesced settle unit.
pub const SETTLE_ATTEMPTS: &str = "var/lib/panoptikon-gw/dhcp-settle-attempts";
pub const SETTLE_UNIT: &str = "panoptikon-gw-dhcp-settle";
pub const MAX_SETTLE_FOLLOWUPS: u32 = 10;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
const LOCK_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub domain: String,
    pub names_file: String,
    pub lock: String,
    pub leases: String,
    pub register: bool,
    pub protected_names: BTreeSet<String>,
    pub protected_ips: BTreeSet<String>,
    pub ptr_owned: BTreeSet<String>,
    pub lan_net: u64,
    pub lan_mask: u64,
}

fn words(v: &str) -> BTreeSet<String> {
    v.split_whitespace().map(str::to_string).collect()
}

/// Parse the `NAME=value` / `NAME="value"` assignments of a hook script.
pub fn parse_policy(script: &str) -> Result<Policy> {
    let get = |name: &str| -> Option<String> {
        script.lines().find_map(|l| {
            let v = l.trim().strip_prefix(&format!("{name}="))?;
            Some(v.trim().trim_matches('"').to_string())
        })
    };
    let need = |name: &str| get(name).ok_or_else(|| anyhow!("dhcp-event: {name} not set"));
    let num = |name: &str| -> Result<u64> {
        need(name)?
            .parse()
            .with_context(|| format!("dhcp-event: {name} is not a number"))
    };
    Ok(Policy {
        domain: need("DOMAIN")?,
        names_file: need("NAMES_FILE")?,
        lock: get("LOCK").unwrap_or_else(|| DEFAULT_LOCK.into()),
        leases: get("LEASES").unwrap_or_else(|| "/var/lib/misc/dnsmasq.leases".into()),
        register: need("REGISTER_DYNAMIC")? == "1",
        protected_names: words(&get("PROTECTED_NAMES").unwrap_or_default()),
        protected_ips: words(&get("PROTECTED_IPS").unwrap_or_default()),
        ptr_owned: words(&get("PTR_OWNED_IPS").unwrap_or_default()),
        lan_net: num("LAN_NET")?,
        lan_mask: num("LAN_MASK")?,
    })
}

fn under(root: &Path, abs: &str) -> PathBuf {
    root.join(abs.trim_start_matches('/'))
}

fn is_label(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

fn ipv4_num(s: &str) -> Option<u64> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut n = 0u64;
    for p in parts {
        if p.is_empty() || p.len() > 3 || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        let v: u64 = p.parse().ok()?;
        if v > 255 {
            return None;
        }
        n = n * 256 + v;
    }
    Some(n)
}

const HEADER: &str = "# runtime DHCP registrations, written by dhcp-event only\nserver:\n";
/// Default runtime file when no hook is rendered (DHCP removed).
pub const DEFAULT_NAMES_FILE: &str = "/var/lib/unbound/panoptikon/dhcp-dynamic.conf";
/// DHCP lock of every hook version; also taken when no hook is rendered.
pub const DEFAULT_LOCK: &str = "/run/panoptikon-gw-dhcp-names.lock";

/// (name, ip) of the A records of a runtime file.
fn existing_records(text: &str, domain: &str) -> Vec<(String, String)> {
    let suffix = format!(".{domain}.");
    text.lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("local-data: \"")?;
            let mut f = rest.trim_end_matches('"').split_whitespace();
            let fq = f.next()?;
            if f.next()? != "A" {
                return None;
            }
            let ip = f.next()?.to_string();
            Some((fq.strip_suffix(&suffix)?.to_string(), ip))
        })
        .collect()
}

/// The runtime file: the records already there (registered by DHCP events)
/// that the policy still allows, plus every active lease of the lease file.
/// A union: a lease file that is empty or partial (read during a dnsmasq
/// rewrite) can only add records, never remove them; expired leases are
/// removed by dnsmasq's `del` events. A lease wins over an older record for
/// the same name or address.
pub fn render_names(p: &Policy, current: &str, leases: &str, now: u64) -> String {
    let mut o = String::from(HEADER);
    if !p.register {
        return o;
    }
    let allowed = |name: &str, ip: &str| -> bool {
        is_label(name)
            && !p.protected_names.contains(name)
            && !p.protected_ips.contains(ip)
            && ipv4_num(ip).is_some_and(|n| n & p.lan_mask == p.lan_net)
    };
    // name -> ip, in insertion order of names
    let mut names: Vec<(String, String)> = existing_records(current, &p.domain)
        .into_iter()
        .filter(|(n, ip)| allowed(n, ip))
        .collect();
    let mut from_leases = BTreeSet::new();
    for line in leases.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 {
            continue;
        }
        let ends: u64 = f[0].parse().unwrap_or(1);
        if ends != 0 && ends <= now {
            continue;
        }
        let ip = f[2].to_string();
        let name = f[3].to_ascii_lowercase();
        if !allowed(&name, &ip) || !from_leases.insert(name.clone()) {
            continue; // first lease of a name wins
        }
        names.retain(|(n, i)| *n != name && *i != ip);
        names.push((name, ip));
    }
    let mut seen = BTreeSet::new();
    for (name, ip) in names {
        if !seen.insert(name.clone()) {
            continue;
        }
        let fq = format!("{name}.{}", p.domain);
        o.push_str(&format!("\tlocal-data: \"{fq}. A {ip}\"\n"));
        if !p.ptr_owned.contains(&ip) {
            o.push_str(&format!("\tlocal-data-ptr: \"{ip} {fq}.\"\n"));
        }
    }
    o
}

/// A consistent copy of the lease file: two reads 300 ms apart must be
/// identical and end in a complete line (dnsmasq rewrites it in place).
pub fn read_leases_stable(path: &Path) -> Result<String> {
    if !path.exists() {
        return Ok(String::new());
    }
    for _ in 0..10 {
        let a = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        std::thread::sleep(Duration::from_millis(300));
        let b = std::fs::read(path)?;
        if a == b && (a.is_empty() || a.ends_with(b"\n")) {
            return String::from_utf8(a).context("lease file is not UTF-8");
        }
    }
    bail!("{} keeps changing; not rebuilt", path.display())
}

fn lock_with_timeout(path: &Path) -> Result<Option<File>> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let t0 = Instant::now();
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) if t0.elapsed() < LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

/// Run a command with a deadline; kill it on timeout.
pub fn run_bounded(cmd: &mut Command, limit: Duration) -> Result<bool> {
    let mut child = cmd.spawn().context("starting command")?;
    let t0 = Instant::now();
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok(st.success());
        }
        if t0.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("no parent"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
    }
    std::fs::rename(&tmp, path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rebuild {
    Changed,
    Unchanged,
    /// The DHCP lock stayed busy for 5 s.
    Busy,
}

/// Regenerate the runtime file from the lease file under the active policy.
/// A change leaves an unbound reload owed (`RELOAD_PENDING`), so the next
/// settle loads it even when unbound itself was not restarted.
pub fn rebuild(root: &Path, now: u64) -> Result<Rebuild> {
    let hook = root.join(HOOK);
    let Ok(script) = std::fs::read_to_string(&hook) else {
        // No DHCP rendered (removed): an empty policy, no dynamic names may
        // stay served. Under the DHCP lock: an event of the previous
        // generation may still be running.
        let Some(_lock) = lock_with_timeout(&under(root, DEFAULT_LOCK))? else {
            return Ok(Rebuild::Busy);
        };
        let file = under(root, DEFAULT_NAMES_FILE);
        return match std::fs::read_to_string(&file) {
            Ok(t) if t != HEADER => {
                write_atomic(&root.join(RELOAD_PENDING), b"1\n")?;
                write_atomic(&file, HEADER.as_bytes())?;
                Ok(Rebuild::Changed)
            }
            _ => Ok(Rebuild::Unchanged),
        };
    };
    let p = parse_policy(&script)?;
    let Some(_lock) = lock_with_timeout(&under(root, &p.lock))? else {
        return Ok(Rebuild::Busy);
    };
    let leases = read_leases_stable(&under(root, &p.leases))?;
    let file = under(root, &p.names_file);
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    let new = render_names(&p, &current, &leases, now);
    if current == new {
        return Ok(Rebuild::Unchanged);
    }
    write_atomic(&root.join(RELOAD_PENDING), b"1\n")?;
    write_atomic(&file, new.as_bytes())?;
    Ok(Rebuild::Changed)
}

fn reload_unbound() -> Result<bool> {
    run_bounded(
        Command::new("unbound-control").args(["-q", "reload"]),
        CONTROL_TIMEOUT,
    )
}

/// Ask for one follow-up settle in 30 s, at most `MAX_SETTLE_FOLLOWUPS` per
/// chain (a chain starts at `settle --first`).
fn schedule_followup(root: &Path) {
    let counter = root.join(SETTLE_ATTEMPTS);
    let n: u32 = std::fs::read_to_string(&counter)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if n >= MAX_SETTLE_FOLLOWUPS {
        eprintln!("dhcp-names: {MAX_SETTLE_FOLLOWUPS} follow-ups done; giving up until the next apply or DHCP change");
        return;
    }
    let _ = write_atomic(&counter, format!("{}\n", n + 1).as_bytes());
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "panoptikon-gw".into());
    // A unit name used once: a follow-up can arm the next one while its own
    // transient units are still loaded, and a new chain (the next apply or a
    // rollback) never collides with units of the previous one. The counter
    // only bounds the chain.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let ok = run_bounded(
        Command::new("systemd-run")
            .args([
                "--quiet",
                "--collect",
                &format!("--unit={SETTLE_UNIT}-{}-{stamp}", n + 1),
                "--on-active=30",
                &exe,
                "dhcp-names",
                "settle",
                "--root",
            ])
            .arg(root),
        CONTROL_TIMEOUT,
    )
    .unwrap_or(false);
    if !ok {
        eprintln!("dhcp-names: could not schedule follow-up {}", n + 1);
    }
}

/// Rebuild, then reload unbound if the file changed or an earlier reload is
/// still owed. Never blocks for long: a busy lock or a failed reload leaves
/// the work to one coalesced follow-up.
/// `first`: called by apply/rollback (resets the follow-up budget and always
/// schedules one follow-up to catch an event that was already running).
pub fn settle(root: &Path, now: u64, first: bool) -> Result<()> {
    if first {
        let _ = std::fs::remove_file(root.join(SETTLE_ATTEMPTS));
    }
    let marker = root.join(RELOAD_PENDING);
    let outcome = rebuild(root, now)?;
    if outcome == Rebuild::Busy {
        schedule_followup(root);
        return Ok(());
    }
    if outcome == Rebuild::Changed || marker.exists() {
        if reload_unbound()? {
            let _ = std::fs::remove_file(&marker);
        } else {
            write_atomic(&marker, b"1\n")?;
            schedule_followup(root);
            return Ok(());
        }
    }
    if first || outcome == Rebuild::Changed {
        schedule_followup(root);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        parse_policy(
            "DOMAIN=\"home.test\"\nNAMES_FILE=\"/x/n.conf\"\nREGISTER_DYNAMIC=1\nPROTECTED_NAMES=\" nas gw \"\nPROTECTED_IPS=\" 10.0.0.10 10.0.0.1 \"\nPTR_OWNED_IPS=\" 10.0.0.30 \"\nLAN_NET=167772160\nLAN_MASK=4294967040\n",
        )
        .unwrap()
    }

    #[test]
    fn parses_old_and_new_hooks() {
        let p = policy();
        assert_eq!(p.domain, "home.test");
        assert!(p.protected_names.contains("nas"));
        assert_eq!(p.leases, "/var/lib/misc/dnsmasq.leases");
        // r1 hooks have no PTR_OWNED_IPS / LEASES: defaults.
        let r1 = parse_policy(
            "DOMAIN=\"d\"\nNAMES_FILE=\"/n\"\nREGISTER_DYNAMIC=0\nLAN_NET=0\nLAN_MASK=0\n",
        )
        .unwrap();
        assert!(r1.ptr_owned.is_empty() && !r1.register);
    }

    #[test]
    fn renders_active_allowed_leases_only() {
        let p = policy();
        let leases = "100 aa 10.0.0.50 Laptop *\n5 bb 10.0.0.51 old *\n100 cc 10.0.0.52 nas *\n100 dd 10.0.0.10 thief *\n0 ee 10.0.0.30 web *\n100 ff 10.0.1.5 out *\n100 gg 10.0.0.53 laptop *\n";
        let o = render_names(&p, "", leases, 10);
        assert!(o.contains("local-data: \"laptop.home.test. A 10.0.0.50\""));
        assert!(o.contains("local-data-ptr: \"10.0.0.50 laptop.home.test.\""));
        assert!(o.contains("local-data: \"web.home.test. A 10.0.0.30\""));
        assert!(!o.contains("10.0.0.30 web"), "PTR owned by configuration");
        for gone in ["old", "nas.", "thief", "10.0.1.5", "10.0.0.53"] {
            assert!(!o.contains(gone), "{gone}");
        }
    }

    #[test]
    fn rebuild_is_a_union_with_the_registered_records() {
        let p = policy();
        let current = "server:\n\tlocal-data: \"tablet.home.test. A 10.0.0.60\"\n\tlocal-data: \"nas.home.test. A 10.0.0.61\"\n\tlocal-data: \"moved.home.test. A 10.0.0.62\"\n";
        // Empty lease file (dnsmasq stalled after ftruncate): nothing lost
        // except what the policy forbids.
        let o = render_names(&p, current, "", 10);
        assert!(o.contains("tablet.home.test. A 10.0.0.60"));
        assert!(!o.contains("nas.home.test"));
        // A lease moves a name and takes over an address.
        let o = render_names(
            &p,
            current,
            "100 aa 10.0.0.70 moved *\n100 bb 10.0.0.60 phone *\n",
            10,
        );
        assert!(o.contains("moved.home.test. A 10.0.0.70") && !o.contains("10.0.0.62"));
        assert!(o.contains("phone.home.test. A 10.0.0.60") && !o.contains("tablet"));
    }

    #[test]
    fn bounded_commands_are_killed() {
        let t0 = Instant::now();
        let ok = run_bounded(Command::new("sleep").arg("5"), Duration::from_millis(300)).unwrap();
        assert!(!ok);
        assert!(t0.elapsed() < Duration::from_secs(3));
    }
}

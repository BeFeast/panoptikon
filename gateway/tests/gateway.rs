//! End-to-end tests of panoptikon-gw on the synthetic pfSense fixture.
//!
//! Golden files live in tests/golden/. Regenerate them with
//! `UPDATE_GOLDEN=1 cargo test -p panoptikon-gw` and review the diff.

use std::path::{Path, PathBuf};
use std::process::Command;

use panoptikon_gw::check::Issues;
use panoptikon_gw::import::{import_pfsense, ImportOptions};
use panoptikon_gw::model::DesiredState;
use panoptikon_gw::overlay::{self, Overlay};
use panoptikon_gw::render::{self, canonical_json, RenderedFile};
use panoptikon_gw::{diff, leases};

const NOW: i64 = 1_796_299_200; // 2026-12-03 12:00:00 UTC

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn fixtures() -> PathBuf {
    root().join("tests/fixtures/pfsense")
}
fn golden() -> PathBuf {
    root().join("tests/golden")
}
fn update_golden() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn opts() -> ImportOptions {
    ImportOptions::default()
}

fn fixture_xml() -> String {
    std::fs::read_to_string(fixtures().join("config.xml")).unwrap()
}

fn import_str(xml: &str) -> Result<(DesiredState, Issues), Issues> {
    import_pfsense(xml.as_bytes(), None, &opts())
}

fn import_fixture() -> DesiredState {
    match import_pfsense(
        fixture_xml().as_bytes(),
        Some(&fixtures().join("api")),
        &opts(),
    ) {
        Ok((s, _)) => s,
        Err(i) => panic!("fixture import failed:\n{}", i.report()),
    }
}

fn fixture_overlay() -> Overlay {
    serde_json::from_str(
        &std::fs::read_to_string(root().join("tests/fixtures/overlay.json")).unwrap(),
    )
    .unwrap()
}

/// Imported fixture with the synthetic overlay merged (what a deploy renders).
fn merged_fixture() -> DesiredState {
    overlay::apply(&import_fixture(), &fixture_overlay())
        .unwrap_or_else(|i| panic!("{}", i.report()))
        .0
}

fn rendered() -> Vec<RenderedFile> {
    render::render(&import_fixture(), Some(&fixture_overlay()))
        .unwrap_or_else(|i| panic!("{}", i.report()))
}

fn content<'a>(files: &'a [RenderedFile], path: &str) -> &'a str {
    &files
        .iter()
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("{path} not rendered"))
        .content
}

fn first_difference(a: &str, b: &str) -> String {
    for (n, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            return format!("line {}:\n  golden: {x}\n  actual: {y}", n + 1);
        }
    }
    format!(
        "length differs (golden {} lines, actual {} lines)",
        a.lines().count(),
        b.lines().count()
    )
}

fn check_golden_file(rel: &str, actual: &str) {
    let p = golden().join(rel);
    if update_golden() {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, actual).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&p).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; run UPDATE_GOLDEN=1 cargo test -p panoptikon-gw",
            p.display()
        )
    });
    assert!(
        want == actual,
        "{rel} differs from golden ({}); run UPDATE_GOLDEN=1 cargo test -p panoptikon-gw and review",
        first_difference(&want, actual)
    );
}

fn list_tree(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(
                    p.strip_prefix(dir)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    out.sort();
    out
}

// ------------------------------------------------------------------ golden

#[test]
fn golden_desired_state() {
    check_golden_file("desired-state.json", &canonical_json(&import_fixture()));
}

#[test]
fn golden_render_tree() {
    let files = rendered();
    let dir = golden().join("render");
    if update_golden() {
        let _ = std::fs::remove_dir_all(&dir);
        render::write_tree(&files, &dir).unwrap();
        return;
    }
    let want = list_tree(&dir);
    let have: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    assert_eq!(want, have, "rendered file set differs from golden");
    for f in &files {
        check_golden_file(&format!("render/{}", f.path), &f.content);
    }
}

#[test]
fn golden_leases() {
    let state = merged_fixture();
    let (text, report, _) = leases::convert(
        &fixtures().join("api/status_dhcp_server_leases.json"),
        &state,
        NOW,
    )
    .unwrap_or_else(|i| panic!("{}", i.report()));
    assert_eq!(report.converted, 3);
    assert_eq!(report.skipped_static, 1); // pfSense static
    assert_eq!(report.moved_to_reservation, 1); // overlay camera's MAC, lease elsewhere
    assert_eq!(report.skipped_expired, 2);
    assert_eq!(report.skipped_reserved, 2); // console IP + overlay camera IP
    check_golden_file("dnsmasq.leases", &text);
}

#[test]
fn import_and_render_are_deterministic() {
    let a = import_fixture();
    let b = import_fixture();
    assert_eq!(canonical_json(&a), canonical_json(&b));
    let o = fixture_overlay();
    assert_eq!(
        render::render(&a, None).unwrap(),
        render::render(&b, None).unwrap()
    );
    assert_eq!(
        render::render(&a, Some(&o)).unwrap(),
        render::render(&b, Some(&o)).unwrap()
    );
    // A state read back from its own JSON renders identically.
    let back: DesiredState = serde_json::from_str(&canonical_json(&a)).unwrap();
    assert_eq!(
        render::render(&back, Some(&o)).unwrap(),
        render::render(&a, Some(&o)).unwrap()
    );
}

// ------------------------------------------------------------------ import

#[test]
fn fixture_imports_with_expected_warnings() {
    let (state, issues) = import_pfsense(
        fixture_xml().as_bytes(),
        Some(&fixtures().join("api")),
        &opts(),
    )
    .unwrap_or_else(|i| panic!("{}", i.report()));
    let w = issues.warnings.join("\n");
    for needle in [
        "ppps/ppp \"pppoe1\"",         // dead PPP entry
        "OPT1_DHCP",                   // gateway on a missing interface
        "inside the dynamic range",    // console reservation
        "IPv6 LAN allow rule ignored", // default IPv6 rule
        "system/dnsallowoverride",
        // pfSense 2.8 real-world shapes accepted with a warning:
        "DHCP client identifier ignored",
        "username is set (value not shown)",
        "policy route via the WAN gateway WAN_PPPOE",
        "dump file(s) not compared",
    ] {
        assert!(w.contains(needle), "missing warning {needle:?} in:\n{w}");
    }
    assert_eq!(
        state.source.api_cross_checked,
        vec![
            "firewall_nat_outbound_mode.json",
            "firewall_nat_port_forwards.json",
            "services_dhcp_servers.json",
            "services_dns_resolver_host_overrides.json",
            "services_dns_resolver_settings.json"
        ]
    );
    // pfSense names stay in the state; Linux names are render parameters.
    assert_eq!(state.wan.pfsense_nic, "vtnet0");
    assert_eq!(state.lan.pfsense_nic, "vtnet1");
    assert_eq!(state.host, None);
    assert_eq!(state.wan.monitor.ip, Some("192.0.2.53".parse().unwrap()));
    let dhcp = state.dhcp.as_ref().unwrap();
    assert_eq!(dhcp.reservations.len(), 5);
    assert!(dhcp
        .reservations
        .iter()
        .all(|r| r.mac == r.mac.to_ascii_lowercase()));
    assert_eq!(dhcp.domain, "home.example.test");
    assert_eq!(state.nat.port_forwards.len(), 4);
    assert_eq!(state.nat.outbound_mode, "hybrid");
    assert!(state.nat.outbound_mappings[0].static_port);
    let vpn = &state.nat.outbound_mappings[1];
    assert_eq!(vpn.source, "10.99.0.10/32");
    assert_eq!(vpn.source_port, Some(41641));
    assert!(vpn.static_port);
    assert_eq!(state.dns.host_overrides.len(), 7);
    let web = state
        .dns
        .host_overrides
        .iter()
        .find(|h| h.host == "web")
        .unwrap();
    assert_eq!(web.ips.len(), 2);
    assert!(state.dns.forward_tls_upstream && state.dns.dnssec);
    assert_eq!(state.ddns.len(), 1);
}

#[test]
fn vlan_fixture_is_refused() {
    let xml = std::fs::read_to_string(fixtures().join("config-vlan.xml")).unwrap();
    let issues = import_str(&xml).expect_err("VLAN config must be refused");
    let e = issues.errors.join("\n");
    assert!(e.contains("pfsense/vlans"), "{e}");
    assert!(e.contains("interfaces/opt1"), "{e}");
}

fn refused_with(xml: &str, needle: &str) {
    match import_str(xml) {
        Ok(_) => panic!("import accepted a config that should fail with {needle:?}"),
        Err(i) => {
            let e = i.errors.join("\n");
            assert!(e.contains(needle), "expected {needle:?} in errors:\n{e}");
        }
    }
}

#[test]
fn unknown_and_unsupported_elements_are_refused() {
    let base = fixture_xml();
    let cases: &[(&str, &str, &str)] = &[
        (
            "<unbound>\n",
            "<unbound>\n\t\t<frobnicate></frobnicate>\n",
            "unbound/frobnicate",
        ),
        (
            "<unbound>\n",
            "<unbound>\n\t\t<prefetch></prefetch>\n",
            "unbound/prefetch",
        ),
        (
            "<unbound>\n",
            "<unbound>\n\t\t<msgcachesize>64</msgcachesize>\n",
            "unbound/msgcachesize",
        ),
        (
            "</pfsense>",
            "<frobnicate/></pfsense>",
            "pfsense/frobnicate",
        ),
        (
            "<hostname>gw</hostname>",
            "<hostname>gw</hostname><ipv6allow></ipv6allow>",
            "system/ipv6allow",
        ),
        (
            "<openvpn></openvpn>",
            "<openvpn><openvpn-server><vpnid>1</vpnid></openvpn-server></openvpn>",
            "pfsense/openvpn",
        ),
        (
            "<defaultgw4>WAN_PPPOE</defaultgw4>",
            "<gateway_group><name>G</name></gateway_group><defaultgw4>WAN_PPPOE</defaultgw4>",
            "gateways/gateway_group",
        ),
        (
            "<port>3478</port>",
            "<port>3478-3480</port>",
            "not a single port number",
        ),
        (
            "<mode>hybrid</mode>",
            "<mode>advanced</mode>",
            "nat/outbound/mode",
        ),
        (
            "<disablenatreflection>yes</disablenatreflection>",
            "",
            "NAT reflection is enabled",
        ),
        (
            "<dnsserver>1.0.0.1</dnsserver>",
            "<dnsserver>9.9.9.9</dnsserver>",
            "no known DNS-over-TLS name",
        ),
        (
            "<ports>vtnet0</ports>",
            "<ports>vtnet0.7</ports>",
            "WAN must be untagged",
        ),
        (
            "<ipaddr>pppoe</ipaddr>",
            "<ipaddr>dhcp</ipaddr>",
            "only PPPoE WAN",
        ),
        (
            "<name>RESTAPI</name>",
            "<name>haproxy</name>",
            "package \"haproxy\"",
        ),
    ];
    for (from, to, needle) in cases {
        assert!(base.contains(from), "fixture lacks {from:?}");
        refused_with(&base.replacen(from, to, 1), needle);
    }
    // A filter rule beyond the supported set.
    refused_with(
        &base.replacen(
            "<filter>",
            "<filter><rule><type>block</type><interface>lan</interface><ipprotocol>inet</ipprotocol><source><any></any></source><destination><any></any></destination></rule>",
            1,
        ),
        "only the default LAN allow rules",
    );
    // pfSense 2.8 shapes that stay refused when the feature is really used.
    for (from, to, needle) in [
        (
            "<dhcpbackend>isc</dhcpbackend>",
            "<dhcpbackend>kea</dhcpbackend>",
            "pfsense/dhcpbackend",
        ),
        (
            "<gateway>WAN_PPPOE</gateway>",
            "<gateway>OTHER_GW</gateway>",
            "policy routing via gateway \"OTHER_GW\"",
        ),
        (
            "<sourceport>41641</sourceport>",
            "<sourceport>41641:41650</sourceport>",
            "not a single port number",
        ),
        (
            "<target>wanip</target>",
            "<target>192.0.2.77</target>",
            "/target: value",
        ),
        (
            "<gateway></gateway>\n\t\t\t<name>WAN_PPPOE</name>",
            "<gateway>192.0.2.1</gateway>\n\t\t\t<name>WAN_PPPOE</name>",
            "WAN gateway must be dynamic",
        ),
        (
            "<tracker>1700000001</tracker>",
            "<tracker>1700000001</tracker><type>block</type>",
            "must be a pass rule on WAN",
        ),
    ] {
        assert!(base.contains(from), "fixture lacks {from:?}");
        refused_with(&base.replacen(from, to, 1), needle);
    }
    refused_with(
        &base.replacen(
            "<protocol>udp</protocol>\n\t\t\t\t<source>\n\t\t\t\t\t<network>10.99.0.10/32",
            "<source>\n\t\t\t\t\t<network>10.99.0.10/32",
            1,
        ),
        "a source port needs protocol",
    );

    // Duplicate reservation IP.
    refused_with(
        &base.replacen(
            "<ipaddr>10.99.0.11</ipaddr>",
            "<ipaddr>10.99.0.10</ipaddr>",
            1,
        ),
        "IP already reserved",
    );
    // Reservation outside the subnet.
    refused_with(
        &base.replacen(
            "<ipaddr>10.99.0.11</ipaddr>",
            "<ipaddr>10.98.0.11</ipaddr>",
            1,
        ),
        "outside LAN",
    );
}

#[test]
fn host_interfaces_are_render_parameters() {
    let base = import_fixture();
    // Defaults: the Debian 13 VM's predictable names.
    let plain = render::render(&base, None).unwrap();
    assert!(content(&plain, "etc/ppp/peers/wan").contains("\nnic-ens18\n"));
    assert!(content(&plain, "etc/dnsmasq.d/panoptikon-dhcp.conf").contains("\ninterface=ens19\n"));
    assert!(content(&plain, "etc/nftables.conf").contains("iifname \"ens19\" udp dport"));
    assert!(content(&plain, "etc/sysctl.d/90-panoptikon-gw.conf")
        .contains("net.ipv4.conf.ens19.rp_filter = 1"));

    let with = |v: serde_json::Value| -> Result<Vec<RenderedFile>, Issues> {
        let o: Overlay = serde_json::from_value(v).unwrap();
        render::render(&base, Some(&o))
    };
    let files = with(serde_json::json!({
        "schema_version": 1,
        "host": {"interfaces": {"wan_nic": "enp1s0", "lan_nic": "enp2s0"}}
    }))
    .unwrap();
    for f in &files {
        if f.path == "MANIFEST.json" {
            continue;
        }
        assert!(
            !f.content.contains("ens18") && !f.content.contains("ens19"),
            "{} still names a default NIC",
            f.path
        );
    }
    assert!(content(&files, "etc/ppp/peers/wan").contains("\nnic-enp1s0\n"));
    assert!(content(&files, "etc/dnsmasq.d/panoptikon-dhcp.conf").contains("\ninterface=enp2s0\n"));
    // One field given: the other keeps its default.
    let files = with(
        serde_json::json!({"schema_version": 1, "host": {"interfaces": {"lan_nic": "enp2s0"}}}),
    )
    .unwrap();
    assert!(content(&files, "etc/ppp/peers/wan").contains("\nnic-ens18\n"));

    for (wan, lan, needle) in [
        ("ens18", "ens18", "same interface"),
        ("ens18.7", "ens19", "VLAN"),
        ("bad name", "ens19", "not a valid interface name"),
    ] {
        let e = with(serde_json::json!({
            "schema_version": 1,
            "host": {"interfaces": {"wan_nic": wan, "lan_nic": lan}}
        }))
        .expect_err("must refuse")
        .errors
        .join("\n");
        assert!(e.contains(needle), "{wan}/{lan}: {e}");
    }
}

/// Snapshots replace secret values with REDACTED; that is accepted (only
/// presence is checked) and never emitted.
#[test]
fn redacted_secrets_are_accepted_and_never_emitted() {
    let xml = fixture_xml()
        .replace(&base64_of("FIXTURE-PPPOE-PASSWORD"), "REDACTED")
        .replace(&base64_of("FIXTURE-DEAD-PPP-PASSWORD"), "REDACTED")
        .replace("FIXTURE-CF-TOKEN-0123456789abcdef", "REDACTED");
    assert!(!xml.contains("FIXTURE-CF-TOKEN"));
    let (state, _) = import_str(&xml).unwrap_or_else(|i| panic!("{}", i.report()));
    assert!(!canonical_json(&state).contains("REDACTED"));
    for f in render::render(&state, Some(&fixture_overlay())).unwrap() {
        assert!(!f.content.contains("REDACTED"), "{}", f.path);
    }
    // An empty secret is still refused.
    let empty = xml.replacen(
        "<password><![CDATA[REDACTED]]></password>",
        "<password></password>",
        1,
    );
    refused_with(&empty, "PPPoE password is empty");
}

fn base64_of(s: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(s)
}

#[test]
fn api_resolver_settings_mismatch_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    for f in std::fs::read_dir(fixtures().join("api")).unwrap() {
        let p = f.unwrap().path();
        std::fs::copy(&p, tmp.path().join(p.file_name().unwrap())).unwrap();
    }
    let p = tmp.path().join("services_dns_resolver_settings.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    // Base64 of the same text is accepted too.
    let text = v["data"]["custom_options"].as_str().unwrap().to_string();
    v["data"]["custom_options"] = serde_json::Value::String(base64_of(&text));
    std::fs::write(&p, v.to_string()).unwrap();
    import_pfsense(fixture_xml().as_bytes(), Some(tmp.path()), &opts())
        .unwrap_or_else(|i| panic!("{}", i.report()));
    // Different text or flags are refused.
    v["data"]["custom_options"] = serde_json::Value::String(format!("{text}# extra\n"));
    v["data"]["regdhcp"] = serde_json::Value::Bool(false);
    std::fs::write(&p, v.to_string()).unwrap();
    let e = import_pfsense(fixture_xml().as_bytes(), Some(tmp.path()), &opts())
        .expect_err("mismatch")
        .errors
        .join("\n");
    assert!(e.contains("resolver custom_options"), "{e}");
    assert!(e.contains("regdhcp is false in the API"), "{e}");
}

#[test]
fn api_cross_check_mismatch_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    for f in std::fs::read_dir(fixtures().join("api")).unwrap() {
        let p = f.unwrap().path();
        std::fs::copy(&p, tmp.path().join(p.file_name().unwrap())).unwrap();
    }
    let pf = tmp.path().join("firewall_nat_port_forwards.json");
    let text = std::fs::read_to_string(&pf)
        .unwrap()
        .replace("\"2222\"", "\"2223\"");
    std::fs::write(&pf, text).unwrap();
    let issues =
        import_pfsense(fixture_xml().as_bytes(), Some(tmp.path()), &opts()).expect_err("mismatch");
    let e = issues.errors.join("\n");
    assert!(e.contains("tcp 2222"), "{e}");
    assert!(e.contains("tcp 2223"), "{e}");
}

// ------------------------------------------------------------------ semantics

#[test]
fn every_configured_item_is_rendered() {
    let state = merged_fixture();
    let files = rendered();
    let unbound = content(&files, "etc/unbound/unbound.conf.d/panoptikon.conf");
    let names = content(&files, "etc/unbound/panoptikon/dhcp-static.conf");
    let custom = content(&files, "etc/unbound/panoptikon/custom-options.conf");
    let dnsmasq = content(&files, "etc/dnsmasq.d/panoptikon-dhcp.conf");
    let hosts = content(&files, "etc/panoptikon-gw/dhcp-hosts");
    let nft = content(&files, "etc/nftables.conf");
    let all_dns = format!("{unbound}{names}{custom}");

    for h in &state.dns.host_overrides {
        for ip in &h.ips {
            let rr = if ip.is_ipv4() { "A" } else { "AAAA" };
            assert!(unbound.contains(&format!("local-data: \"{}. {rr} {ip}\"", h.fqdn())));
            assert!(
                all_dns.contains(&format!("local-data-ptr: \"{ip} ")),
                "PTR for host override {} {ip}",
                h.fqdn()
            );
            for a in &h.aliases {
                assert!(unbound.contains(&format!("local-data: \"{}. {rr} {ip}\"", a.fqdn())));
            }
        }
    }
    let dhcp = state.dhcp.as_ref().unwrap();
    for r in &dhcp.reservations {
        assert!(
            hosts.contains(&format!("\n{},{}", r.mac, r.ip)),
            "reservation {} missing",
            r.mac
        );
        if r.hostname.is_some() {
            assert!(
                all_dns.contains(&format!("local-data-ptr: \"{} ", r.ip)),
                "PTR for reservation {} missing",
                r.ip
            );
        }
    }
    assert!(hosts.contains("\naa:bb:cc:00:00:03,10.99.0.12,tv,3600\n"));
    assert!(dnsmasq.contains("\ndhcp-hostsfile=/etc/panoptikon-gw/dhcp-hosts\n"));
    assert!(!dnsmasq.contains("dhcp-host="));
    for p in &state.nat.port_forwards {
        assert!(
            nft.contains(&format!(
                "dport {} dnat to {}:{}",
                p.external_port, p.target, p.target_port
            )),
            "port forward {} missing",
            p.external_port
        );
    }
    assert!(nft.contains("meta l4proto { tcp, udp } th dport 3478 dnat to 10.99.0.40:3478"));
    assert!(nft.contains("ip saddr 10.99.0.150 masquerade comment \"static port"));
    assert!(nft.contains(
        "oifname \"ppp0\" ip saddr 10.99.0.10 udp sport 41641 masquerade comment \"static port"
    ));

    let co = state.dns.custom_options.as_ref().unwrap();
    assert!(custom.contains(&co.verbatim), "custom options not verbatim");
    for z in [
        "local-zone: \"lab.example.test.\" redirect",
        "local-zone: \"media.example.test.\" redirect",
        "local-zone: \"direct.lab.example.test.\" transparent",
        "local-zone: \"printer.lab.example.test.\" transparent",
    ] {
        assert!(custom.contains(z), "{z} missing");
    }
    assert_eq!(co.parsed.local_zones.len(), 4);
    assert!(unbound.contains("forward-addr: 1.1.1.1@853#cloudflare-dns.com"));
    assert!(unbound.contains("forward-addr: 1.0.0.1@853#cloudflare-dns.com"));
    assert!(unbound.contains("local-zone: \"home.example.test.\" transparent"));
    // The custom options include comes last so its clauses cannot swallow ours.
    let last_clause = unbound
        .lines()
        .rfind(|l| !l.starts_with('#') && !l.trim().is_empty())
        .unwrap();
    assert!(last_clause.contains("custom-options.conf"), "{last_clause}");
}

#[test]
fn services_are_not_reachable_from_wan() {
    let files = rendered();
    let nft = content(&files, "etc/nftables.conf");
    let input = nft
        .split("chain input {")
        .nth(1)
        .and_then(|s| s.split("\n\t}").next())
        .expect("input chain");
    for line in input
        .lines()
        .map(str::trim)
        .filter(|l| l.contains("accept"))
    {
        let ok = line == "ct state established,related accept"
            || line.starts_with("iif \"lo\" ")
            || line.starts_with("iifname \"ens19\" ");
        assert!(ok, "unexpected accept in input chain: {line}");
        assert!(!line.contains("ppp0") && !line.contains("ens18"), "{line}");
    }
    assert!(input.contains("policy drop;"));
    assert!(input.contains("iifname \"ppp0\" drop"));
    let forward = nft.split("chain forward {").nth(1).unwrap();
    assert!(forward.contains("iifname \"ppp0\" oifname \"ens19\" ct status dnat accept"));

    let unbound = content(&files, "etc/unbound/unbound.conf.d/panoptikon.conf");
    let ifaces: Vec<&str> = unbound
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("interface:"))
        .collect();
    assert_eq!(ifaces, vec!["interface: 10.99.0.1", "interface: 127.0.0.1"]);
    assert!(unbound.contains("access-control: 0.0.0.0/0 refuse"));

    let dnsmasq = content(&files, "etc/dnsmasq.d/panoptikon-dhcp.conf");
    for l in ["port=0", "interface=ens19", "bind-interfaces"] {
        assert!(dnsmasq.lines().any(|x| x == l), "{l}");
    }
    assert!(dnsmasq.lines().any(|l| l.trim() == "no-ping"));
    // systemd-resolved gives up port 53, LLMNR and mDNS; the host asks unbound.
    let resolved = content(&files, "etc/systemd/resolved.conf.d/panoptikon.conf");
    for l in [
        "[Resolve]",
        "DNS=127.0.0.1",
        "DNSStubListener=no",
        "LLMNR=no",
        "MulticastDNS=no",
    ] {
        assert!(resolved.lines().any(|x| x == l), "{l}");
    }
    let resolv = content(&files, "etc/resolv.conf");
    assert!(resolv.contains("\nnameserver 127.0.0.1\nsearch home.example.test\n"));
    assert_eq!(
        resolv
            .lines()
            .filter(|l| l.starts_with("nameserver"))
            .count(),
        1
    );
    let chrony = content(&files, "etc/chrony/conf.d/panoptikon.conf");
    assert!(chrony.contains("bindaddress 10.99.0.1\n"));
    assert!(chrony.contains("allow 10.99.0.0/24\n"));
}

#[test]
fn mss_clamp_and_sysctl() {
    let files = rendered();
    let nft = content(&files, "etc/nftables.conf");
    assert!(nft.contains(
        "oifname \"ppp0\" tcp flags & (syn | rst) == syn tcp option maxseg size > 1452 tcp option maxseg size set 1452"
    ));
    let sysctl = content(&files, "etc/sysctl.d/90-panoptikon-gw.conf");
    for l in [
        "net.ipv4.ip_forward = 1",
        "net.ipv6.conf.all.disable_ipv6 = 1",
        "net.ipv6.conf.all.forwarding = 0",
        "net.ipv6.conf.all.accept_ra = 0",
        "net.netfilter.nf_conntrack_max = 65536",
        "net.netfilter.nf_conntrack_udp_timeout_stream = 180",
        "net.ipv4.conf.ens19.rp_filter = 1",
    ] {
        assert!(sysctl.lines().any(|x| x == l), "{l}");
    }
    let peer = content(&files, "etc/ppp/peers/wan");
    for l in [
        "plugin pppoe.so",
        "nic-ens18",
        "persist",
        "maxfail 0",
        "holdoff 5",
        "defaultroute",
        "noipdefault",
        "mtu 1492",
        "mru 1492",
        "lcp-echo-interval 10",
        "lcp-echo-failure 6",
    ] {
        assert!(peer.lines().any(|x| x == l), "{l}");
    }
}

#[test]
fn every_file_has_header_and_manifest_lists_modes() {
    let files = rendered();
    for f in &files {
        if f.path == "MANIFEST.json" {
            assert!(f
                .content
                .contains("\"generated_by\": \"generated by panoptikon-gw, do not edit\""));
            continue;
        }
        let head: Vec<&str> = f.content.lines().take(2).collect();
        assert!(
            head.iter()
                .any(|l| l.contains("generated by panoptikon-gw, do not edit")),
            "{} lacks the header",
            f.path
        );
        if f.content.starts_with("#!") {
            assert_eq!(f.mode, 0o755, "{}", f.path);
        }
        if f.path.ends_with(".template") {
            assert_eq!(f.mode, 0o600, "{}", f.path);
        }
    }
    let manifest: serde_json::Value =
        serde_json::from_str(content(&files, "MANIFEST.json")).unwrap();
    assert_eq!(manifest["files"].as_array().unwrap().len(), files.len() - 1);
}

#[test]
fn secrets_never_appear_in_outputs() {
    use base64::Engine;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let secrets = [
        "FIXTURE-PPPOE-PASSWORD".to_string(),
        b64("FIXTURE-PPPOE-PASSWORD"),
        "FIXTURE-DEAD-PPP-PASSWORD".to_string(),
        b64("FIXTURE-DEAD-PPP-PASSWORD"),
        "fixture-pppoe-user".to_string(),
        "fixture-old-user".to_string(),
        "FIXTURE-CF-TOKEN".to_string(),
        "0123456789abcdef".to_string(),
        // dyndns <username>: never echoed, never stored.
        "fedcba9876543210".to_string(),
        "fixturefixture".to_string(),
        "RklYVFVSRS1LRVk".to_string(),
    ];
    let state = import_fixture();
    let mut outputs = vec![("desired-state.json".to_string(), canonical_json(&state))];
    for f in render::render(&state, Some(&fixture_overlay())).unwrap() {
        outputs.push((f.path, f.content));
    }
    let (leases, _, _) = leases::convert(
        &fixtures().join("api/status_dhcp_server_leases.json"),
        &state,
        NOW,
    )
    .unwrap();
    outputs.push(("dnsmasq.leases".into(), leases));
    // Import diagnostics must not leak them either.
    let vlan = std::fs::read_to_string(fixtures().join("config-vlan.xml")).unwrap();
    outputs.push((
        "vlan import report".into(),
        import_str(&vlan).unwrap_err().report(),
    ));
    for (name, text) in &outputs {
        for s in &secrets {
            assert!(!text.contains(s.as_str()), "{s:?} leaked into {name}");
        }
    }
    // References are there instead.
    let peer = render::render(&state, None).unwrap();
    let chap = content(&peer, "etc/ppp/chap-secrets.template");
    assert!(chap.contains("{{infisical://infrastructure/prod/pfsense/pppoe-password}}"));
    assert!(chap.contains("{{infisical://infrastructure/prod/pfsense/pppoe-user}}"));
    let tok = content(&peer, "etc/panoptikon-gw/cloudflare-ddns.token.template");
    assert!(tok.contains("{{infisical://external/prod/cloudflare/api-token-ddns-oklabs-me}}"));
}

#[test]
fn render_refuses_an_invalid_state() {
    let mut state = import_fixture();
    let dhcp = state.dhcp.as_mut().unwrap();
    let ip = dhcp.reservations[0].ip;
    dhcp.reservations[1].ip = ip;
    let e = render::render(&state, None)
        .expect_err("must refuse")
        .errors
        .join("\n");
    assert!(e.contains("IP already reserved"), "{e}");

    let mut state = import_fixture();
    state
        .dns
        .custom_options
        .as_mut()
        .unwrap()
        .verbatim
        .push_str("local-zone: \"x.test.\" static\n");
    let e = render::render(&state, None)
        .expect_err("must refuse")
        .errors
        .join("\n");
    assert!(e.contains("does not match"), "{e}");
}

#[test]
fn diff_reports_changes_by_identity() {
    let a = import_fixture();
    assert_eq!(diff::diff(&a, &a), "");
    let mut b = a.clone();
    b.nat.port_forwards.retain(|p| p.external_port != 2222);
    b.dhcp.as_mut().unwrap().reservations[0].hostname = Some("nas2".into());
    b.dns.host_overrides.reverse(); // order alone is not a change
    let d = diff::diff(&a, &b);
    assert!(
        d.contains("- nat.port_forwards[tcp 2222].target: 10.99.0.10"),
        "{d}"
    );
    assert!(
        d.contains("~ dhcp.reservations[aa:bb:cc:00:00:01].hostname: nas -> nas2"),
        "{d}"
    );
    assert!(!d.contains("host_overrides"), "{d}");
}

#[test]
fn overlay_reservations() {
    let (state, issues) = overlay::apply(&import_fixture(), &fixture_overlay())
        .unwrap_or_else(|i| panic!("{}", i.report()));
    let dhcp = state.dhcp.as_ref().unwrap();
    assert_eq!(dhcp.reservations.len(), 7);
    let cam = dhcp
        .reservations
        .iter()
        .find(|r| r.ip.to_string() == "10.99.0.160")
        .unwrap();
    assert!(cam.from_overlay);
    assert_eq!(cam.mac, "aa:bb:cc:00:02:01");
    assert!(
        issues
            .warnings
            .iter()
            .any(|w| w.contains("10.99.0.160") && w.contains("inside the dynamic range")),
        "{:?}",
        issues.warnings
    );
    // Imported state JSON is unchanged by the field (skipped when false).
    assert!(!canonical_json(&import_fixture()).contains("from_overlay"));

    let files = rendered();
    let dnsmasq = content(&files, "etc/panoptikon-gw/dhcp-hosts");
    assert!(dnsmasq.contains(
        "# overlay (not in pfSense): Doorbell camera (inside the dynamic range)\naa:bb:cc:00:02:01,10.99.0.160,camera-1\n"
    ), "{dnsmasq}");
    assert!(dnsmasq.contains("# overlay (not in pfSense)\naa:bb:cc:00:02:02,10.99.0.14,sensor-1\n"));
    let names = content(&files, "etc/unbound/panoptikon/dhcp-static.conf");
    assert!(names.contains(
        "\t# overlay (not in pfSense)\n\tlocal-data: \"camera-1.home.example.test. A 10.99.0.160\""
    ));
    assert!(names.contains("local-data-ptr: \"10.99.0.160 camera-1.home.example.test.\""));
    let manifest = content(&files, "MANIFEST.json");
    assert!(manifest.contains("\"overlay_sha256\""));
    let plain = render::render(&import_fixture(), None).unwrap();
    assert!(!content(&plain, "MANIFEST.json").contains("overlay_sha256"));
    assert_eq!(
        manifest
            .lines()
            .find(|l| l.contains("desired_state_sha256")),
        content(&plain, "MANIFEST.json")
            .lines()
            .find(|l| l.contains("desired_state_sha256")),
    );

    let base = import_fixture();
    let bad = |mac: &str, ip: &str| -> String {
        let o: Overlay = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "dhcp": {"extra_reservations": [{"mac": mac, "ip": ip, "hostname": "x"}]}
        }))
        .unwrap();
        overlay::apply(&base, &o)
            .expect_err("must refuse")
            .errors
            .join("\n")
    };
    assert!(
        bad("aa:bb:cc:00:00:01", "10.99.0.161").contains("MAC clashes with imported reservation")
    );
    assert!(bad("aa:bb:cc:00:09:01", "10.99.0.10").contains("IP clashes with imported reservation"));
    assert!(bad("aa:bb:cc:00:09:01", "10.98.0.10").contains("outside LAN"));
    assert!(bad("not-a-mac", "10.99.0.161").contains("MAC is not valid"));
    let v2: Overlay = serde_json::from_value(serde_json::json!({"schema_version": 2})).unwrap();
    assert!(overlay::apply(&base, &v2).is_err());
    assert!(
        serde_json::from_value::<Overlay>(serde_json::json!({"schema_version": 1, "dns": {}}))
            .is_err()
    );
}

// ------------------------------------------------------------------ scripts

fn have(tool: &str) -> bool {
    panoptikon_gw::validate::find_tool(tool).is_some()
}

/// Run the rendered dhcp-event script against a scratch names file with a
/// stub unbound-control, as dnsmasq would.
#[test]
fn dhcp_event_script_behaviour() {
    if !["sh", "awk", "flock", "mktemp", "tr"]
        .iter()
        .all(|t| have(t))
    {
        eprintln!("SKIPPED dhcp_event_script_behaviour: sh/awk/flock/mktemp/tr not all installed");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // Runtime file: absent until the first registration, in a directory
    // the script creates itself.
    let names = dir.join("var/unbound/dhcp-dynamic.conf");
    let script = content(&files, "usr/local/lib/panoptikon-gw/dhcp-event")
        .replace(
            "NAMES_FILE=\"/var/lib/unbound/panoptikon/dhcp-dynamic.conf\"",
            &format!("NAMES_FILE=\"{}\"", names.display()),
        )
        .replace(
            "LOCK=\"/run/panoptikon-gw-dhcp-names.lock\"",
            &format!("LOCK=\"{}/lock\"", dir.display()),
        );
    let script_path = dir.join("dhcp-event");
    std::fs::write(&script_path, script).unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let calls = dir.join("calls.log");
    for (tool, body) in [
        (
            "unbound-control",
            format!("#!/bin/sh\necho \"$*\" >> \"{}\"\n", calls.display()),
        ),
        ("logger", "#!/bin/sh\nexit 0\n".to_string()),
    ] {
        let p = bin.join(tool);
        std::fs::write(&p, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = |args: &[&str]| {
        let st = Command::new("sh")
            .arg(&script_path)
            .args(args)
            .env("PATH", &path)
            .status()
            .unwrap();
        assert!(st.success(), "{args:?}");
        std::fs::read_to_string(&names).unwrap_or_default()
    };

    let before = "# runtime DHCP registrations, written by dhcp-event only\nserver:\n";
    let a = "local-data: \"laptop.home.example.test. A 10.99.0.120\"";
    let p = "local-data-ptr: \"10.99.0.120 laptop.home.example.test.\"";
    let t = run(&["add", "aa:bb:cc:00:01:01", "10.99.0.120", "Laptop"]);
    assert!(t.contains(a) && t.contains(p), "{t}");
    // Renewal does not duplicate.
    let t = run(&["old", "aa:bb:cc:00:01:01", "10.99.0.120", "laptop"]);
    assert_eq!(t.matches(a).count(), 1, "{t}");
    // Same IP, new name: old A and PTR replaced.
    let t = run(&["add", "aa:bb:cc:00:01:01", "10.99.0.120", "laptop2"]);
    assert!(!t.contains(a) && !t.contains(p), "{t}");
    assert!(t.contains("local-data-ptr: \"10.99.0.120 laptop2.home.example.test.\""));
    // Hostile or invalid input changes nothing.
    for args in [
        ["add", "x", "10.99.0.121", "evil;rm -rf /"],
        ["add", "x", "10.99.0.121", "-bad"],
        ["add", "x", "10.99.0.121", "a\nlocal-zone: \"x.\" static"],
        ["add", "x", "10.99.0.121", "\"quoted\""],
        ["add", "x", "10.98.0.5", "outside"],
        ["add", "x", "10.99.0.010", "octal"],
        ["add", "x", "10.99.0.1999", "bigoctet"],
        ["add", "x", "10.99.0.12", "steal-static-ip"],
        ["add", "x", "10.99.0.122", "nas"],
        ["add", "x", "10.99.0.122", "printer"],
    ] {
        let after = run(&args);
        assert!(!after.contains("10.99.0.121"), "{args:?}\n{after}");
        assert!(!after.contains("x.\" static"), "{args:?}");
        assert!(
            !after.contains("10.98.0.5") && !after.contains("10.99.0.010"),
            "{args:?}"
        );
        assert!(
            !after.contains("steal-static-ip") && !after.contains("10.99.0.122"),
            "{args:?}"
        );
    }
    // An address with a configured PTR (host override) gets only an A record.
    let t = run(&["add", "aa:bb:cc:00:01:02", "10.99.0.40", "webclient"]);
    assert!(
        t.contains("local-data: \"webclient.home.example.test. A 10.99.0.40\""),
        "{t}"
    );
    assert!(!t.contains("local-data-ptr: \"10.99.0.40 "), "{t}");
    let t = run(&["del", "aa:bb:cc:00:01:02", "10.99.0.40", "webclient"]);
    assert!(!t.contains("10.99.0.40"), "{t}");
    // Release removes A and PTR; only the header is left.
    let t = run(&["del", "aa:bb:cc:00:01:01", "10.99.0.120", "laptop2"]);
    assert!(!t.contains("10.99.0.120"), "{t}");
    assert_eq!(t, before);
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(
        !log.contains("40.0.99.10.in-addr.arpa"),
        "a configured PTR must not be touched: {log}"
    );
    assert!(
        log.contains("local_data laptop.home.example.test. A 10.99.0.120"),
        "{log}"
    );
    assert!(
        log.contains("local_data 120.0.99.10.in-addr.arpa. PTR laptop.home.example.test."),
        "{log}"
    );
    assert!(
        log.contains("local_data_remove laptop.home.example.test."),
        "{log}"
    );
}

// ------------------------------------------------------------------ CLI

fn gw() -> Command {
    Command::new(env!("CARGO_BIN_EXE_panoptikon-gw"))
}

#[test]
fn cli_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state.json");
    let out = gw()
        .args(["import-pfsense", "--config-xml"])
        .arg(fixtures().join("config.xml"))
        .arg("--api-dir")
        .arg(fixtures().join("api"))
        .arg("--out")
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&state).unwrap(),
        canonical_json(&import_fixture())
    );

    let rendered_dir = tmp.path().join("rendered");
    let overlay_path = root().join("tests/fixtures/overlay.json");
    let st = gw()
        .args(["render", "--state"])
        .arg(&state)
        .arg("--overlay")
        .arg(&overlay_path)
        .arg("--out")
        .arg(&rendered_dir)
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(
        std::fs::read_to_string(rendered_dir.join("MANIFEST.json")).unwrap(),
        std::fs::read_to_string(golden().join("render/MANIFEST.json")).unwrap()
    );
    // Refuses to render into a non-empty directory.
    let st = gw()
        .args(["render", "--state"])
        .arg(&state)
        .arg("--out")
        .arg(&rendered_dir)
        .status()
        .unwrap();
    assert_eq!(st.code(), Some(2));

    let out = gw()
        .args(["validate", "--rendered"])
        .arg(&rendered_dir)
        .args(["--require", "manifest"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("PASS     manifest"), "{text}");
    assert!(!text.contains("FAIL"), "{text}");
    assert!(out.status.success(), "{text}");

    // Tampering is caught by the manifest check.
    std::fs::write(rendered_dir.join("etc/nftables.conf"), "flush ruleset\n").unwrap();
    let out = gw()
        .args(["validate", "--rendered"])
        .arg(&rendered_dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    let leases_out = tmp.path().join("dnsmasq.leases");
    let st = gw()
        .args(["import-leases", "--api-leases"])
        .arg(fixtures().join("api/status_dhcp_server_leases.json"))
        .arg("--state")
        .arg(&state)
        .arg("--overlay")
        .arg(&overlay_path)
        .arg("--out")
        .arg(&leases_out)
        .args(["--now", &NOW.to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(
        std::fs::read_to_string(&leases_out).unwrap(),
        std::fs::read_to_string(golden().join("dnsmasq.leases")).unwrap()
    );

    let st = gw()
        .args(["diff", "--state"])
        .arg(&state)
        .arg("--state-b")
        .arg(&state)
        .status()
        .unwrap();
    assert!(st.success());
    let out = gw()
        .args(["diff", "--state"])
        .arg(&state)
        .arg("--state-b")
        .arg(&state)
        .arg("--overlay-b")
        .arg(&overlay_path)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("+ dhcp.reservations[aa:bb:cc:00:02:01].hostname: camera-1"),
        "{text}"
    );

    let vlan_out = tmp.path().join("vlan.json");
    let out = gw()
        .args(["import-pfsense", "--config-xml"])
        .arg(fixtures().join("config-vlan.xml"))
        .arg("--out")
        .arg(&vlan_out)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!vlan_out.exists());
    assert!(String::from_utf8_lossy(&out.stderr).contains("ERROR"));
}

// ------------------------------------------------------------------ review 2026-12-03

fn ptr_lines(files: &[RenderedFile]) -> Vec<(String, String)> {
    files
        .iter()
        .flat_map(|f| f.content.lines())
        .filter_map(|l| l.trim().strip_prefix("local-data-ptr: \""))
        .map(|l| {
            let l = l.trim_end_matches('"');
            let (ip, name) = l.split_once(' ').unwrap();
            (ip.to_string(), name.to_string())
        })
        .collect()
}

#[test]
fn one_ptr_per_address() {
    let files = rendered();
    let ptrs = ptr_lines(&files);
    let mut seen = std::collections::BTreeMap::new();
    for (ip, name) in &ptrs {
        assert!(
            seen.insert(ip.clone(), name.clone()).is_none(),
            "two PTRs for {ip}"
        );
    }
    // Three overrides share 10.99.0.30: the first by FQDN wins, as in pfSense.
    assert_eq!(seen["10.99.0.30"], "alpha.example.test.");
    // A host override owns the PTR over the static DHCP name on the same IP.
    assert_eq!(seen["10.99.0.10"], "nas.home.example.test.");
    assert_eq!(seen["10.99.0.1"], "gw.home.example.test.");
    assert_eq!(seen["10.99.0.12"], "tv.home.example.test.");
    // The other names still have their A records.
    let unbound = content(&files, "etc/unbound/unbound.conf.d/panoptikon.conf");
    for n in ["ingress.example.test", "grafana.home.example.test"] {
        assert!(
            unbound.contains(&format!("local-data: \"{n}. A 10.99.0.30\"")),
            "{n}"
        );
    }
}

#[test]
fn dns_rebinding_protection() {
    let files = rendered();
    let unbound = content(&files, "etc/unbound/unbound.conf.d/panoptikon.conf");
    let lines: Vec<&str> = unbound.lines().map(str::trim).collect();
    // Direction 1: private answers from upstream are stripped.
    for a in [
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "169.254.0.0/16",
        "127.0.0.0/8",
        "::ffff:0:0/96",
        "fd00::/8",
        "fe80::/10",
    ] {
        assert!(
            lines.contains(&format!("private-address: {a}").as_str()),
            "{a}"
        );
    }
    // Direction 2, pfSense semantics: without domain overrides nothing is
    // exempted. The system domain, host override domains and redirect zones
    // are answered from local data, which private-address never strips.
    assert!(!unbound.contains("private-domain:"), "{unbound}");
    assert!(unbound.contains("local-data: \"nas.home.example.test. A 10.99.0.10\""));
    assert!(unbound.contains("local-data: \"ingress.example.test. A 10.99.0.30\""));
    assert!(unbound.contains("local-zone: \"home.example.test.\" transparent"));

    // A domain override (and only it) gets the exemption, plus its forward
    // zone and, with DNSSEC on, domain-insecure.
    let xml = fixture_xml().replacen(
        "\t</unbound>",
        "\t\t<domainoverrides>\n\t\t\t<domain>Corp.Example.Test</domain>\n\t\t\t<ip>10.99.0.53</ip>\n\t\t\t<descr><![CDATA[Office DNS &amp; AD]]></descr>\n\t\t</domainoverrides>\n\t\t<domainoverrides>\n\t\t\t<domain>corp.example.test</domain>\n\t\t\t<ip>10.99.0.54@5353</ip>\n\t\t\t<descr></descr>\n\t\t</domainoverrides>\n\t</unbound>",
        1,
    );
    let (state, _) = import_str(&xml).unwrap_or_else(|i| panic!("{}", i.report()));
    assert_eq!(state.dns.domain_overrides.len(), 1);
    assert_eq!(state.dns.domain_overrides[0].servers.len(), 2);
    let with = render::render(&state, None).unwrap();
    let u = content(&with, "etc/unbound/unbound.conf.d/panoptikon.conf");
    let exempt: Vec<&str> = u
        .lines()
        .filter_map(|l| l.trim().strip_prefix("private-domain: "))
        .collect();
    assert_eq!(exempt, vec!["\"corp.example.test.\""]);
    assert!(u.contains("\tdomain-insecure: \"corp.example.test.\"\n"));
    assert!(u.contains(
        "# Domain override corp.example.test: Office DNS & AD\nforward-zone:\n\tname: \"corp.example.test.\"\n\tforward-addr: 10.99.0.53@53\n\tforward-addr: 10.99.0.54@5353\n"
    ));
    assert!(u.contains("private-address: 10.0.0.0/8"));
    assert!(u.contains("local-data: \"nas.home.example.test. A 10.99.0.10\""));
    // Reverse zones and per-override TLS stay refused.
    for (from, to, needle) in [
        (
            "<domain>Corp.Example.Test</domain>",
            "<domain>99.10.in-addr.arpa</domain>",
            "reverse-zone",
        ),
        (
            "<descr><![CDATA[Office DNS &amp; AD]]></descr>",
            "<forward_tls_upstream></forward_tls_upstream>",
            "forward_tls_upstream",
        ),
        (
            "<ip>10.99.0.53</ip>",
            "<ip>2001:db8::53</ip>",
            "IPv6 is not supported",
        ),
    ] {
        refused_with(&xml.replacen(from, to, 1), needle);
    }
    let custom = content(&files, "etc/unbound/panoptikon/custom-options.conf");
    assert!(custom.contains("local-zone: \"lab.example.test.\" redirect"));

    // pfSense "disable DNS rebinding checks" turns it off.
    let xml = fixture_xml().replacen(
        "<protocol>https</protocol>",
        "<protocol>https</protocol>\n\t\t\t<nodnsrebindcheck></nodnsrebindcheck>",
        1,
    );
    let (state, _) = import_str(&xml).unwrap();
    assert!(!state.dns.rebind_protection);
    let off = render::render(&state, None).unwrap();
    let u = content(&off, "etc/unbound/unbound.conf.d/panoptikon.conf");
    assert!(!u.contains("private-address:") && !u.contains("private-domain:"));
}

#[test]
fn systemd_ordering_units_and_pppd() {
    let files = rendered();
    let dropin = content(
        &files,
        "etc/systemd/system/ppp@wan.service.d/10-panoptikon-gw.conf",
    );
    // Bound: ppp@wan stops whenever nftables stops, never starts without it.
    assert!(dropin.contains("\nBindsTo=nftables.service\n"));
    assert!(!dropin.contains("Requires="));
    assert!(dropin.contains("\nAfter=nftables.service\n"));
    let nft = content(
        &files,
        "etc/systemd/system/nftables.service.d/10-panoptikon-gw.conf",
    );
    assert!(nft.contains("\nBefore=network-pre.target ppp@wan.service\n"));
    // Starting nftables brings the WAN back after a stop.
    assert!(nft.contains("\nWants=network-pre.target ppp@wan.service\n"));
    let tmpfiles = content(&files, "etc/tmpfiles.d/panoptikon-gw.conf");
    assert!(tmpfiles.contains("\nd /var/lib/unbound/panoptikon 0755 root root -\n"));
    let peer = content(&files, "etc/ppp/peers/wan");
    assert!(peer.lines().any(|l| l == "noipv6"));
    let manifest: serde_json::Value =
        serde_json::from_str(content(&files, "MANIFEST.json")).unwrap();
    let units: Vec<&str> = manifest["units_to_enable"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        units,
        vec![
            "chrony.service",
            "dnsmasq.service",
            "nftables.service",
            "panoptikon-gw-api.service",
            "panoptikon-gw-ddns-force.timer",
            "panoptikon-gw-ddns.timer",
            "panoptikon-gw-lan-monitor.timer",
            "panoptikon-gw-priv.socket",
            "panoptikon-gw-wan-monitor.timer",
            "ppp@wan.service",
            "systemd-resolved.service",
            "unbound.service",
        ]
    );
    // Every unit listed for enablement is rendered.
    for u in units.iter().filter(|u| u.starts_with("panoptikon-gw")) {
        content(&files, &format!("etc/systemd/system/{u}"));
    }
    let nftc = content(&files, "etc/nftables.conf");
    assert!(nftc.contains("ip saddr 10.99.0.0/24 udp sport 500 udp dport 500 masquerade comment"));
    let dnsmasq = content(&files, "etc/dnsmasq.d/panoptikon-dhcp.conf");
    assert!(dnsmasq.contains("blocks other DHCP replies"));
}

#[test]
fn comments_decode_html_entities() {
    let files = rendered();
    let unbound = content(&files, "etc/unbound/unbound.conf.d/panoptikon.conf");
    assert!(unbound.contains("# alpha.example.test: Proxy & first name on its address\n"));
    assert!(unbound.contains("# grafana.home.example.test: Dashboards - behind the proxy\n"));
    for f in &files {
        assert!(
            !f.content.contains("&mdash;") && !f.content.contains("&amp;"),
            "{}",
            f.path
        );
    }
}

fn stub_bin(dir: &Path, tools: &[(&str, String)]) -> String {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (tool, body) in tools {
        let p = bin.join(tool);
        std::fs::write(&p, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[test]
fn wan_monitor_behaviour() {
    if !["sh", "sed", "awk", "mktemp", "timeout", "date"]
        .iter()
        .all(|t| have(t))
    {
        eprintln!("SKIPPED wan_monitor_behaviour: tools missing");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let state = dir.join("state/wan-monitor.json");
    let conf = dir.join("wan-monitor.conf");
    let alerts = dir.join("alerts.log");
    // Rendered config: peer monitor IP, secondary target and alert command
    // from the overlay, hysteresis default 3.
    let rendered_conf = content(&files, "etc/panoptikon-gw/wan-monitor.conf");
    assert!(rendered_conf.contains("\nMONITOR_IP=\"192.0.2.53\"\n"));
    assert!(rendered_conf.contains("\nSECONDARY_IP=\"198.51.100.53\"\n"));
    assert!(rendered_conf.contains("\nCONSECUTIVE=3\n"));
    assert!(rendered_conf.contains("ALERT_CMD='logger -t gw-alert'"));
    std::fs::write(
        &conf,
        rendered_conf.replace(
            "ALERT_CMD='logger -t gw-alert'",
            &format!("ALERT_CMD='echo \"$@\" >> {}'", alerts.display()),
        ),
    )
    .unwrap();
    let script = content(&files, "usr/local/lib/panoptikon-gw/wan-monitor")
        .replace(
            "CONF=\"/etc/panoptikon-gw/wan-monitor.conf\"",
            &format!("CONF=\"{}\"", conf.display()),
        )
        .replace(
            "STATE_FILE=\"/var/lib/panoptikon-gw/wan-monitor.json\"",
            &format!("STATE_FILE=\"{}\"", state.display()),
        );
    let script_path = dir.join("wan-monitor");
    std::fs::write(&script_path, script).unwrap();
    // The stub answers per target from a mode file named after the address.
    let modes = dir.join("modes");
    std::fs::create_dir(&modes).unwrap();
    let path = stub_bin(
        dir,
        &[
            (
                "ping",
                format!(
                    "#!/bin/sh\nfor a; do t=$a; done\ncase \"$(cat {}/$t)\" in\n ok) echo '10 packets transmitted, 10 received, 0% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 9.1/12.7/20.3/2.0 ms' ;;\n slow) echo '10 packets transmitted, 10 received, 0% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 250.1/260.4/300.3/2.0 ms' ;;\n lossy) echo '10 packets transmitted, 7 received, 30% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 9.1/12.7/20.3/2.0 ms' ;;\n *) echo '10 packets transmitted, 0 received, 100% packet loss, time 4504ms'; exit 1 ;;\nesac\n",
                    modes.display()
                ),
            ),
            ("ip", "#!/bin/sh\nexit 0\n".to_string()),
            ("logger", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let run = |peer: &str, secondary: &str| -> serde_json::Value {
        std::fs::write(modes.join("192.0.2.53"), peer).unwrap();
        std::fs::write(modes.join("198.51.100.53"), secondary).unwrap();
        let st = Command::new("sh")
            .arg(&script_path)
            .env("PATH", &path)
            .status()
            .unwrap();
        assert!(st.success());
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap()
    };
    // First round sets the state at once (no alert for unknown -> up).
    let v = run("ok", "ok");
    assert_eq!(v["state"], "up");
    assert_eq!(v["rtt_avg_ms"], 12);
    assert_eq!(v["monitor_ip"], "192.0.2.53");
    assert_eq!(v["secondary_ip"], "198.51.100.53");
    let since = v["since"].clone();
    // Hysteresis: bad rounds are pending, a good round resets them.
    let v = run("lossy", "ok");
    assert_eq!(v["state"], "up");
    assert_eq!(v["pending_state"], "down");
    assert_eq!(v["pending_count"], 1);
    assert_eq!(run("lossy", "ok")["pending_count"], 2);
    let v = run("ok", "ok");
    assert_eq!(v["state"], "up");
    assert_eq!(v["pending_count"], 0);
    assert_eq!(v["since"], since, "since is kept while the state holds");
    // A flapping line never changes the state.
    for _ in 0..3 {
        assert_eq!(run("lossy", "ok")["state"], "up");
        assert_eq!(run("ok", "ok")["state"], "up");
    }
    // Three bad rounds in a row (degraded or down) change it, one alert
    // naming the failed target.
    run("lossy", "ok");
    run("slow", "ok");
    let v = run("lossy", "ok");
    assert_eq!(v["state"], "down");
    assert_eq!(v["failed_targets"], "peer=192.0.2.53");
    assert_eq!(run("dead", "dead")["state"], "down");
    for _ in 0..2 {
        assert_eq!(run("ok", "ok")["state"], "down");
    }
    assert_eq!(run("ok", "ok")["state"], "up");
    // Outage beyond the ISP: the PPPoE peer answers, the public target not.
    for _ in 0..2 {
        assert_eq!(run("ok", "dead")["state"], "up");
    }
    let v = run("ok", "dead");
    assert_eq!(v["state"], "down");
    assert_eq!(v["failed_targets"], "secondary=198.51.100.53");
    let log = std::fs::read_to_string(&alerts).unwrap();
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        vec![
            "up down 30 12 peer=192.0.2.53",
            "down up 0 12 ",
            "up down 100 0 secondary=198.51.100.53",
        ],
        "{log}"
    );
}

#[test]
fn ddns_dry_run_never_writes() {
    if !["sh", "jq", "grep", "head"].iter().all(|t| have(t)) {
        eprintln!("SKIPPED ddns_dry_run_never_writes: tools missing");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let token = dir.join("token");
    std::fs::write(&token, "# template header\nFixtureToken_123\n").unwrap();
    let calls = dir.join("curl.log");
    let script = content(&files, "usr/local/lib/panoptikon-gw/ddns-update").replace(
        "TOKEN_FILE=\"/etc/panoptikon-gw/cloudflare-ddns.token\"",
        &format!("TOKEN_FILE=\"{}\"", token.display()),
    );
    let script_path = dir.join("ddns-update");
    std::fs::write(&script_path, script).unwrap();
    let curl = format!(
        r#"#!/bin/sh
method=GET; url=""
while [ $# -gt 0 ]; do
  case "$1" in -X) method=$2; shift ;; http*) url=$1 ;; esac
  shift
done
cat > /dev/null
echo "$method $url" >> {log}
case "$method $url" in
  "GET "*"/zones?name="*) echo '{{"success":true,"result":[{{"id":"zone1"}}]}}' ;;
  "GET "*"/dns_records?"*) echo '{{"success":true,"result":[{{"id":"rec1","content":"192.0.2.99"}}]}}' ;;
  *) echo '{{"success":true,"result":{{}}}}' ;;
esac
"#,
        log = calls.display()
    );
    let path = stub_bin(
        dir,
        &[
            ("curl", curl),
            (
                "ip",
                "#!/bin/sh\necho '5: ppp0    inet 192.0.2.10 peer 192.0.2.1/32 scope global ppp0'\n"
                    .to_string(),
            ),
            ("logger", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let run = |arg: Option<&str>| {
        let mut c = Command::new("sh");
        c.arg(&script_path).env("PATH", &path);
        if let Some(a) = arg {
            c.arg(a);
        }
        assert!(c.status().unwrap().success());
    };
    run(Some("--dry-run"));
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(log.lines().all(|l| l.starts_with("GET ")), "{log}");
    run(None);
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(
        log.contains("PUT https://api.cloudflare.com/client/v4/zones/zone1/dns_records/rec1"),
        "{log}"
    );
    assert!(!log.contains("FixtureToken_123"), "token leaked into argv");
}

/// G-1: unbound must start on a fresh host before any DHCP event. The
/// validator checks the include paths statically (AppArmor profile, a
/// directory that exists before unbound starts) and never creates runtime
/// directories itself.
#[test]
fn validate_catches_unbound_runtime_include_problems() {
    use panoptikon_gw::validate::{validate, Status};
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("t");
    render::write_tree(&rendered(), &tree).unwrap();
    let unbound_status = |t: &Path| {
        validate(t)
            .unwrap()
            .into_iter()
            .find(|o| o.name == "unbound")
            .unwrap()
            .status
    };
    let st = unbound_status(&tree);
    assert!(
        matches!(st, Status::Pass | Status::SkippedMissingTool(_)),
        "{st:?}"
    );
    // Without the tmpfiles.d entry nobody creates the runtime directory.
    std::fs::remove_file(tree.join("etc/tmpfiles.d/panoptikon-gw.conf")).unwrap();
    match unbound_status(&tree) {
        Status::Fail(e) => assert!(e.contains("tmpfiles.d"), "{e}"),
        other => panic!("expected FAIL, got {other:?}"),
    }
    // An include outside the AppArmor-readable directories (the old path).
    let tree2 = tmp.path().join("t2");
    render::write_tree(&rendered(), &tree2).unwrap();
    let conf = tree2.join("etc/unbound/unbound.conf.d/panoptikon.conf");
    let text = std::fs::read_to_string(&conf).unwrap().replace(
        "/var/lib/unbound/panoptikon/*.conf",
        "/var/lib/panoptikon-gw/unbound/*.conf",
    );
    std::fs::write(&conf, text).unwrap();
    match unbound_status(&tree2) {
        Status::Fail(e) => assert!(e.contains("AppArmor"), "{e}"),
        other => panic!("expected FAIL, got {other:?}"),
    }
}

// ------------------------------------------------------------------ review r1

fn remove_rule_containing(xml: &str, needle: &str) -> String {
    let at = xml.find(needle).expect("needle");
    let start = xml[..at].rfind("<rule>").unwrap();
    let end = at + xml[at..].find("</rule>").unwrap() + "</rule>".len();
    format!("{}{}", &xml[..start], &xml[end..])
}

/// r1 #4: a forward is imported only if pfSense lets its traffic through:
/// `associated-rule-id` = `pass`, or an enabled, matching, associated WAN
/// pass rule.
#[test]
fn port_forward_filter_association_both_ways() {
    let base = fixture_xml();
    let (state, _) = import_str(&base).unwrap();
    assert!(state
        .nat
        .port_forwards
        .iter()
        .all(|p| p.filter == panoptikon_gw::model::ForwardFilter::AssociatedRule));
    // The associated pass rule is disabled: blocked in pfSense.
    refused_with(
        &base.replacen(
            "<descr><![CDATA[NAT HTTPS to ingress]]></descr>",
            "<descr><![CDATA[NAT HTTPS to ingress]]></descr>\n\t\t\t<disabled></disabled>",
            1,
        ),
        "is disabled; pfSense blocks this forward",
    );
    // No associated rule at all.
    refused_with(
        &remove_rule_containing(&base, "<descr><![CDATA[NAT HTTPS to ingress]]></descr>"),
        "does not exist; pfSense blocks this forward",
    );
    // "None" association: needs a separate rule, unsupported.
    let none = remove_rule_containing(&base, "<descr><![CDATA[NAT HTTPS to ingress]]></descr>")
        .replacen(
            "<associated-rule-id>nat_000000000001</associated-rule-id>",
            "",
            1,
        );
    refused_with(&none, "no filter rule association");
    // The rule passes something else.
    refused_with(
        &base.replacen(
            "<address>10.99.0.30</address>\n\t\t\t\t<port>443</port>",
            "<address>10.99.0.30</address>\n\t\t\t\t<port>444</port>",
            1,
        ),
        "passes tcp 10.99.0.30:444",
    );
    // `pass` association: accepted without a filter rule.
    let pass = remove_rule_containing(&base, "<descr><![CDATA[NAT STUN/TURN]]></descr>").replacen(
        "<associated-rule-id>nat_000000000004</associated-rule-id>",
        "<associated-rule-id>pass</associated-rule-id>",
        1,
    );
    let (st, _) = import_str(&pass).unwrap_or_else(|i| panic!("{}", i.report()));
    let stun = st
        .nat
        .port_forwards
        .iter()
        .find(|p| p.external_port == 3478)
        .unwrap();
    assert_eq!(stun.filter, panoptikon_gw::model::ForwardFilter::Pass);
    // A state without the association does not load, so it cannot render.
    let mut v: serde_json::Value = serde_json::from_str(&canonical_json(&state)).unwrap();
    v["nat"]["port_forwards"][0]
        .as_object_mut()
        .unwrap()
        .remove("filter")
        .expect("filter key");
    assert!(serde_json::from_value::<DesiredState>(v).is_err());
}

/// r1 #5: WAN NIC, LAN NIC and the PPP interface are three different names.
#[test]
fn wan_lan_and_ppp_interfaces_are_distinct() {
    let base = import_fixture();
    for (wan, lan) in [("ens18", "ppp0"), ("ppp0", "ens19"), ("ens18", "lo")] {
        let o: Overlay = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "host": {"interfaces": {"wan_nic": wan, "lan_nic": lan}}
        }))
        .unwrap();
        let e = render::render(&base, Some(&o))
            .expect_err("must refuse")
            .errors
            .join("\n");
        assert!(
            e.contains("same interface") || e.contains("loopback"),
            "{wan}/{lan}: {e}"
        );
    }
}

/// r1 #6: interface metadata cannot inject lines into rendered files.
#[test]
fn pfsense_nic_is_an_interface_identifier() {
    let xml = fixture_xml().replacen(
        "<ports>vtnet0</ports>",
        "<ports>vtnet0\nplugin /tmp/evil.so</ports>",
        1,
    );
    refused_with(&xml, "not an interface identifier");
    let mut state = import_fixture();
    state.wan.pfsense_nic = "vtnet0\nplugin x.so".into();
    let e = render::render(&state, None)
        .expect_err("must refuse")
        .errors
        .join("\n");
    assert!(e.contains("wan.pfsense_nic"), "{e}");
    let mut state = import_fixture();
    state.lan.pfsense_nic = "vtnet1 x".into();
    assert!(render::render(&state, None).is_err());
}

/// r1 #8: a DHCP DNS-update (TSIG) key is refused without being printed.
#[test]
fn secret_values_never_appear_in_errors() {
    for (anchor, field) in [
        (
            "<ddnsdomainkey></ddnsdomainkey>\n\t\t\t<mac_allow>",
            "<ddnsdomainkey>k3Y=</ddnsdomainkey>\n\t\t\t<mac_allow>",
        ),
        (
            "<ddnsdomainkey></ddnsdomainkey>\n\t\t\t\t<tftp>",
            "<ddnsdomainkey>k3Y=</ddnsdomainkey>\n\t\t\t\t<tftp>",
        ),
    ] {
        let base = fixture_xml();
        assert!(base.contains(anchor), "{anchor}");
        let issues = import_str(&base.replacen(anchor, field, 1)).expect_err("must refuse");
        let report = issues.report();
        assert!(
            report.contains("ddnsdomainkey: unsupported secret is set"),
            "{report}"
        );
        assert!(!report.contains("k3Y"), "{report}");
    }
}

// ------------------------------------------------------------------ review r2

/// r2 B5: the associated pass rule must not be narrower or different in
/// ways the rendered firewall would widen.
#[test]
fn associated_pass_rule_must_match_the_redirect_exactly() {
    let base = fixture_xml();
    let https = |from: &str, to: &str| -> String {
        let at = base
            .find("<descr><![CDATA[NAT HTTPS to ingress]]></descr>")
            .unwrap();
        let start = base[..at].rfind("<rule>").unwrap();
        let end = at + base[at..].find("</rule>").unwrap();
        let rule = &base[start..end];
        assert!(rule.contains(from), "{from}");
        format!(
            "{}{}{}",
            &base[..start],
            rule.replacen(from, to, 1),
            &base[end..]
        )
    };
    for (from, to, needle) in [
        (
            "<source>\n\t\t\t\t<any></any>\n\t\t\t</source>",
            "<source>\n\t\t\t\t<address>198.51.100.0/24</address>\n\t\t\t</source>",
            "source <address> instead of any",
        ),
        (
            "<ipprotocol>inet</ipprotocol>",
            "<ipprotocol>inet46</ipprotocol>",
            "address family",
        ),
        (
            "<port>443</port>\n\t\t\t</destination>",
            "<port>443</port>\n\t\t\t\t<not></not>\n\t\t\t</destination>",
            "destination <address>, <not>, <port>",
        ),
    ] {
        refused_with(&https(from, to), needle);
    }
}

// ------------------------------------------------------------------ apply (generations)

use panoptikon_gw::apply::{self as gwapply, link_target};

fn wait_for(mut cond: impl FnMut() -> bool, what: &str) {
    // 60 s: the shared CI runner is often loaded; 15 s timed out there while
    // the same tests pass in seconds on an idle build host.
    for _ in 0..1200 {
        if cond() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

fn state_of(root: &Path) -> gwapply::State {
    gwapply::read_state(root).unwrap()
}

fn start_apply(root: &Path, tree: &Path, timeout: &str) -> std::process::Child {
    gw().args([
        "apply",
        "--foreground",
        "--confirm-timeout",
        timeout,
        "--root",
    ])
    .arg(root)
    .arg("--rendered")
    .arg(tree)
    .stderr(std::process::Stdio::null())
    .spawn()
    .unwrap()
}

fn wait_pending(root: &Path) -> u64 {
    wait_for(
        || {
            gwapply::read_state(root)
                .map(|s| s.pending.is_some())
                .unwrap_or(false)
        },
        "pending",
    );
    state_of(root).pending.unwrap()
}

fn confirm_ok(root: &Path) {
    let out = gw().args(["confirm", "--root"]).arg(root).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Apply + confirm on a scratch root; returns the confirmed generation.
fn apply_confirmed(root: &Path, tree: &Path) -> u64 {
    let mut child = start_apply(root, tree, "30");
    let n = wait_pending(root);
    confirm_ok(root);
    assert!(child.wait().unwrap().success());
    n
}

fn trees(tmp: &Path) -> (PathBuf, PathBuf) {
    let a = tmp.join("a");
    let b = tmp.join("b");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    let mut no_ddns = import_fixture();
    no_ddns.ddns.clear();
    render::write_tree(&render::render(&no_ddns, None).unwrap(), &b).unwrap();
    (a, b)
}

const NFT: &str = "etc/nftables.conf";
const DDNS: &str = "usr/local/lib/panoptikon-gw/ddns-update";

/// r5 #3: nothing is adopted. A rendered path that exists and is not our
/// link (r1, gw-deploy, a distro file) is refused; a clean host is linked.
#[cfg(unix)]
#[test]
fn apply_refuses_unmanaged_paths_and_switches_atomically() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, _) = trees(tmp.path());
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(root.join(NFT), "OLD RULESET\n").unwrap();
    std::os::unix::fs::symlink(
        "../run/systemd/resolve/stub-resolv.conf",
        root.join("etc/resolv.conf"),
    )
    .unwrap();
    let out = gw()
        .args(["apply", "--foreground", "--confirm-timeout", "30", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&a)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("etc/nftables.conf") && err.contains("etc/resolv.conf"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(NFT)).unwrap(),
        "OLD RULESET\n",
        "untouched"
    );
    assert!(!root.join(gwapply::STATE).exists());

    std::fs::remove_file(root.join(NFT)).unwrap();
    std::fs::remove_file(root.join("etc/resolv.conf")).unwrap();
    let n = apply_confirmed(&root, &a);
    assert_eq!(state_of(&root).confirmed, Some(n));
    assert_eq!(gwapply::active_gen(&root), Some(n));
    for rel in [NFT, DDNS, "etc/resolv.conf"] {
        assert_eq!(
            std::fs::read_link(root.join(rel)).unwrap(),
            link_target(rel),
            "{rel}"
        );
    }
    assert_eq!(
        std::fs::read(root.join(NFT)).unwrap(),
        std::fs::read(a.join(NFT)).unwrap()
    );
    // The first previous generation contains only an empty manifest.
    let first = gwapply::gen_path(&root, n - 1);
    assert_eq!(std::fs::read_dir(&first).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(first.join(".manifest.json")).unwrap(),
        "{}"
    );
    assert!(!root.join("etc/ppp/chap-secrets.template").exists());
    let st = start_apply(&root, &a, "30").wait().unwrap();
    assert!(st.success());
    assert_eq!(state_of(&root).confirmed, Some(n));
}
#[test]
fn unconfirmed_generation_rolls_back_and_prunes_links() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, b) = trees(tmp.path());
    let na = apply_confirmed(&root, &a);
    // b drops DDNS: pending, not confirmed -> rolled back to a.
    // Give apply ample headroom above MIN_ACTION_TIMEOUT (1 s) under heavy CI
    // load so the deadline cannot expire during activation (which exits 2).
    let mut child = gw()
        .args(["apply", "--foreground", "--confirm-timeout", "10", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&b)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut saw_pending = false;
    wait_for(
        || {
            if let Ok(s) = gwapply::read_state(&root) {
                if s.pending.is_some() && s.applied {
                    saw_pending = true;
                    return true;
                }
            }
            child.try_wait().unwrap().is_some()
        },
        "pending generation or rollback exit",
    );
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected rollback exit code 1 (saw_pending={saw_pending}), stderr:\n{stderr}"
    );
    let s = state_of(&root);
    assert_eq!((s.confirmed, s.pending), (Some(na), None));
    assert_eq!(gwapply::active_gen(&root), Some(na));
    assert!(root.join(DDNS).exists(), "a's DDNS script is served again");
    // b confirmed: the stale DDNS link is pruned (the links are the inventory).
    let nb = apply_confirmed(&root, &b);
    assert_eq!(gwapply::active_gen(&root), Some(nb));
    assert!(
        std::fs::symlink_metadata(root.join(DDNS)).is_err(),
        "stale link removed"
    );
    // And back to a: the link comes back.
    apply_confirmed(&root, &a);
    assert!(root.join(DDNS).exists());
}

#[test]
fn pending_generation_of_an_earlier_boot_is_switched_back_at_boot() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, b) = trees(tmp.path());
    let na = apply_confirmed(&root, &a);
    let mut child = start_apply(&root, &b, "300");
    let nb = wait_for_applied(&root);
    child.kill().unwrap(); // power loss: no watcher, no backstop
    child.wait().unwrap();
    assert_eq!(gwapply::active_gen(&root), Some(nb));
    // Boot code takes no lock: it must work while a CLI holds it.
    let held = gwapply::lock(&root).unwrap();
    // Same boot (started by hand): left to the guards.
    let st = gw().args(["_boot", "--root"]).arg(&root).status().unwrap();
    assert!(st.success());
    assert_eq!(gwapply::active_gen(&root), Some(nb));
    // After a reboot: switched back to the previous generation.
    let st = gw()
        .args(["_boot", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_BOOT_ID", "a-later-boot")
        .status()
        .unwrap();
    assert!(st.success());
    drop(held);
    let s = state_of(&root);
    assert_eq!((s.confirmed, s.pending), (Some(na), None));
    assert_eq!(gwapply::active_gen(&root), Some(na));
    assert!(root.join(DDNS).exists());
    assert!(
        root.join(gwapply::BOOT_OK).exists(),
        "gated services may start"
    );

    // r5 #2: the switch back fails at boot: no marker, the gated services
    // stay down (fail closed) instead of starting on the candidate.
    let mut child = start_apply(&root, &b, "300");
    let nb2 = wait_for_applied(&root);
    child.kill().unwrap();
    child.wait().unwrap();
    let act_dir = root.join("etc/panoptikon-gw");
    let saved = tmp.path().join("saved-panoptikon-gw");
    std::fs::rename(&act_dir, &saved).unwrap();
    std::fs::write(&act_dir, "not a directory").unwrap(); // the switch cannot happen
    let st = gw()
        .args(["_boot", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_BOOT_ID", "yet-another-boot")
        .status()
        .unwrap();
    assert!(!st.success());
    assert!(
        !root.join(gwapply::BOOT_OK).exists(),
        "no marker after a failed boot unit"
    );
    assert_eq!(state_of(&root).pending, Some(nb2));
    std::fs::remove_file(&act_dir).unwrap();
    std::fs::rename(&saved, &act_dir).unwrap();
}

#[test]
fn damaged_rollback_target_is_refused_at_runtime_and_boot() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, b) = trees(tmp.path());
    let previous = apply_confirmed(&root, &a);
    let mut child = start_apply(&root, &b, "300");
    let pending = wait_for_applied(&root);
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::write(gwapply::gen_path(&root, previous).join(NFT), "damaged\n").unwrap();
    let state = state_of(&root);
    let rollback = gw()
        .args(["rollback", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(rollback.status.code(), Some(2));
    let err = String::from_utf8_lossy(&rollback.stderr);
    assert!(
        err.contains(&format!(
            "generation {previous} failed integrity verification"
        )),
        "{err}"
    );
    assert!(err.contains("etc/nftables.conf: sha256 mismatch"), "{err}");
    assert_eq!(gwapply::active_gen(&root), Some(pending));
    assert_eq!(state_of(&root), state);

    let marker = root.join(gwapply::BOOT_OK);
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, "old marker\n").unwrap();
    let boot = gw()
        .args(["_boot", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_BOOT_ID", "a-later-boot")
        .output()
        .unwrap();
    assert_eq!(boot.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&boot.stderr).contains("sha256 mismatch"));
    assert!(!marker.exists());
    assert_eq!(gwapply::active_gen(&root), Some(pending));
    assert_eq!(state_of(&root), state);

    std::fs::remove_file(gwapply::gen_path(&root, previous).join(".manifest.json")).unwrap();
    let rollback = gw()
        .args(["rollback", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(rollback.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&rollback.stderr)
        .contains("missing or unreadable generation manifest"));
    assert_eq!(gwapply::active_gen(&root), Some(pending));
}

#[test]
fn rollback_retries_pre_apply_sysctl_values() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, _) = trees(tmp.path());
    let previous = apply_confirmed(&root, &a);
    let mut files = render::render(&import_fixture(), None).unwrap();
    let sysctl = files
        .iter_mut()
        .find(|f| f.path == "etc/sysctl.d/90-panoptikon-gw.conf")
        .unwrap();
    sysctl
        .content
        .push_str("net/ipv4/conf/all/log_martians = 1\n");
    let hash = panoptikon_gw::import::sha256_hex(sysctl.content.as_bytes());
    let path = sysctl.path.clone();
    let manifest = files
        .iter_mut()
        .find(|f| f.path == "MANIFEST.json")
        .unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&manifest.content).unwrap();
    for entry in json["files"].as_array_mut().unwrap() {
        if entry["path"] == path {
            entry["sha256"] = hash.clone().into();
        }
    }
    manifest.content = serde_json::to_string(&json).unwrap();
    let candidate = tmp.path().join("with-new-sysctl");
    render::write_tree(&files, &candidate).unwrap();

    let proc = root.join("proc/sys/net/ipv4/conf/all");
    std::fs::create_dir_all(&proc).unwrap();
    std::fs::write(proc.join("log_martians"), "0\n").unwrap();
    std::fs::write(proc.join("rp_filter"), "2\n").unwrap();
    let mut child = start_apply(&root, &candidate, "300");
    let pending = wait_for_applied(&root);
    child.kill().unwrap();
    child.wait().unwrap();
    let saved = [("net/ipv4/conf/all/log_martians".into(), "0".into())].into();
    assert_eq!(state_of(&root).sysctls, saved);

    let fail = root.join(".panoptikon-gw-fail-actions");
    std::fs::write(&fail, "").unwrap();
    let rollback = gw()
        .args(["rollback", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(rollback.status.code(), Some(2));
    assert_eq!(gwapply::active_gen(&root), Some(previous));
    assert_eq!(state_of(&root).restore.unwrap().sysctls, saved);

    std::fs::remove_file(fail).unwrap();
    let retry = gw()
        .args(["_deadline", "--root"])
        .arg(&root)
        .args(["--gen", &pending.to_string()])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&retry.stderr);
    assert!(retry.status.success(), "{log}");
    assert!(log.contains("sysctl --system"), "{log}");
    assert!(
        log.contains("sysctl -w -- net/ipv4/conf/all/log_martians=0"),
        "{log}"
    );
    assert!(state_of(&root).restore.is_none());
}

#[test]
fn apparmor_grants_socket_buffer_capability_only_to_unbound() {
    let unbound = gwapply::merge_apparmor_local("usr.sbin.unbound", "");
    assert!(unbound.lines().any(|line| line == "capability net_admin,"));
    let chrony = gwapply::merge_apparmor_local("usr.sbin.chronyd", "");
    assert!(!chrony.contains("net_admin"));
}

#[test]
fn confirm_is_durable_bounded_and_serialized() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, b) = trees(tmp.path());
    let na = apply_confirmed(&root, &a);
    // The confirm record is the one state file.
    let raw = std::fs::read_to_string(root.join(gwapply::STATE)).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["confirmed"], na);
    assert!(v.get("pending").is_none());

    // Pending: a second apply is refused; a confirm waits for the lock.
    let mut child = start_apply(&root, &b, "300");
    let nb = wait_pending(&root);
    let second = gw()
        .args(["apply", "--foreground", "--confirm-timeout", "30", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&a)
        .output()
        .unwrap();
    assert_eq!(
        second.status.code(),
        Some(2),
        "pending generation blocks a second apply"
    );
    {
        let held = gwapply::lock(&root).unwrap();
        let mut c = gw()
            .args(["confirm", "--root"])
            .arg(&root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(
            c.try_wait().unwrap().is_none(),
            "confirm must wait for the lock"
        );
        drop(held);
        assert!(c.wait().unwrap().success());
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(state_of(&root).confirmed, Some(nb));

    // Late confirm (monotonic deadline passed) and other-boot confirm fail.
    let mut child = start_apply(&root, &a, "300");
    wait_pending(&root);
    let late = gw()
        .args(["confirm", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_UPTIME_OFFSET", "1000")
        .output()
        .unwrap();
    assert!(!late.status.success());
    assert!(String::from_utf8_lossy(&late.stderr).contains("past its deadline"));
    let other = gw()
        .args(["confirm", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_BOOT_ID", "another-boot")
        .output()
        .unwrap();
    assert!(!other.status.success());
    child.kill().unwrap();
    child.wait().unwrap();
    // A stale pending generation (guards gone, deadline + grace passed) does
    // not block the next apply: it is rolled back first.
    let st = gw()
        .args(["apply", "--foreground", "--confirm-timeout", "2", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&b)
        .env("PANOPTIKON_GW_UPTIME_OFFSET", "100000")
        .status()
        .unwrap();
    assert_eq!(
        st.code(),
        Some(0),
        "nothing to do: b is what the rollback restored"
    );
    assert_eq!(state_of(&root).confirmed, Some(nb));
}

#[test]
fn failed_service_restore_is_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, b) = trees(tmp.path());
    let na = apply_confirmed(&root, &a);
    let mut child = start_apply(&root, &b, "300");
    let nb = wait_for_applied(&root);
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::write(root.join(".panoptikon-gw-fail-actions"), "").unwrap();
    let st = gw()
        .args(["_post", "--root"])
        .arg(&root)
        .args(["--gen", &nb.to_string()])
        .status()
        .unwrap();
    assert!(!st.success(), "restoring the services failed");
    let s = state_of(&root);
    assert_eq!(
        gwapply::active_gen(&root),
        Some(na),
        "files switched back anyway"
    );
    assert!(s.restore.is_some(), "restore owed");
    std::fs::remove_file(root.join(".panoptikon-gw-fail-actions")).unwrap();
    let st = gw()
        .args(["_deadline", "--root"])
        .arg(&root)
        .args(["--gen", &nb.to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    assert!(state_of(&root).restore.is_none());
}

/// r5 #4: links the active generation does not serve are reconciled by the
/// next CLI command, even when the command that should have removed them
/// died (crash between the decision and the cleanup).
#[cfg(unix)]
#[test]
fn stale_links_are_reconciled_after_a_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, b) = trees(tmp.path());
    apply_confirmed(&root, &a);
    apply_confirmed(&root, &b);
    assert!(std::fs::symlink_metadata(root.join(DDNS)).is_err());
    // The cleanup did not happen (crash): the stale link is back.
    std::os::unix::fs::symlink(link_target(DDNS), root.join(DDNS)).unwrap();
    // An administrator's own file at a managed path is never removed.
    let other = "etc/ppp/ip-up.d/50-ddns";
    std::fs::write(root.join(other), "admin\n").unwrap();
    let st = start_apply(&root, &b, "30").wait().unwrap();
    assert!(st.success(), "no-op apply");
    assert!(
        std::fs::symlink_metadata(root.join(DDNS)).is_err(),
        "reconciled"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(other)).unwrap(),
        "admin\n"
    );
}

/// r5 #1: confirm only a generation that is active and fully applied, and
/// only the one named, all under the lock.
#[test]
fn confirm_requires_an_applied_active_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, b) = trees(tmp.path());
    let na = apply_confirmed(&root, &a);
    let mut child = start_apply(&root, &b, "300");
    let nb = wait_for_applied(&root);
    let wrong = gw()
        .args(["confirm", "--root"])
        .arg(&root)
        .args(["--gen", &(nb + 7).to_string()])
        .output()
        .unwrap();
    assert!(!wrong.status.success(), "another generation named");
    // Crash after recording pending, before the switch / the actions.
    child.kill().unwrap();
    child.wait().unwrap();
    let mut st = state_of(&root);
    st.applied = false;
    std::fs::write(
        root.join(gwapply::STATE),
        serde_json::to_string(&st).unwrap(),
    )
    .unwrap();
    let out = gw()
        .args(["confirm", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not (fully) active"));
    st.applied = true;
    std::fs::write(
        root.join(gwapply::STATE),
        serde_json::to_string(&st).unwrap(),
    )
    .unwrap();
    // `active` still on the previous generation: refused too.
    #[cfg(unix)]
    {
        let act = root.join(gwapply::ACTIVE);
        std::fs::remove_file(&act).unwrap();
        std::os::unix::fs::symlink(format!("../../var/lib/panoptikon-gw/gen/{na}"), &act).unwrap();
        let out = gw()
            .args(["confirm", "--root"])
            .arg(&root)
            .output()
            .unwrap();
        assert!(!out.status.success());
    }
    let ok = gw()
        .args(["rollback", "--root"])
        .arg(&root)
        .status()
        .unwrap();
    assert!(ok.success());
    assert_eq!(state_of(&root).confirmed, Some(na));
}

fn wait_for_applied(root: &Path) -> u64 {
    wait_for(
        || {
            gwapply::read_state(root)
                .map(|s| s.pending.is_some() && s.applied)
                .unwrap_or(false)
        },
        "applied",
    );
    state_of(root).pending.unwrap()
}
// ------------------------------------------------------------------ dhcp-names

fn dhcp_root(files: &[RenderedFile], hook: Option<&str>) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let h = root.join("usr/local/lib/panoptikon-gw/dhcp-event");
    std::fs::create_dir_all(h.parent().unwrap()).unwrap();
    std::fs::write(
        &h,
        hook.map(str::to_string).unwrap_or_else(|| {
            content(files, "usr/local/lib/panoptikon-gw/dhcp-event").to_string()
        }),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("var/lib/misc")).unwrap();
    std::fs::create_dir_all(root.join("var/lib/unbound/panoptikon")).unwrap();
    tmp
}

fn names_of(root: &Path) -> String {
    std::fs::read_to_string(root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf"))
        .unwrap_or_default()
}

fn epoch_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// r4: rebuild follows the lease file under the active hook's policy (also an
/// r1 hook without PTR_OWNED_IPS/LEASES), never registers configured names.
#[test]
fn dhcp_names_rebuild_follows_leases_and_the_active_policy() {
    let files = rendered();
    let tmp = dhcp_root(&files, None);
    let root = tmp.path();
    let now = epoch_now();
    std::fs::write(
        root.join("var/lib/misc/dnsmasq.leases"),
        format!(
            "{} aa:bb:cc:00:06:01 10.99.0.120 Laptop *\n{} aa:bb:cc:00:06:02 10.99.0.140 oldie *\n{} aa:bb:cc:00:06:03 10.99.0.141 nas *\n{} aa:bb:cc:00:06:04 10.99.0.12 thief *\n",
            now + 3600, now - 10, now + 3600, now + 3600
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf"),
        "server:\n\tlocal-data: \"tablet.home.example.test. A 10.99.0.130\"\n\tlocal-data: \"nas.home.example.test. A 10.99.0.131\"\n",
    )
    .unwrap();
    let st = gw()
        .args(["dhcp-names", "rebuild", "--root"])
        .arg(root)
        .status()
        .unwrap();
    assert!(st.success());
    let t = names_of(root);
    assert!(
        t.contains("local-data: \"laptop.home.example.test. A 10.99.0.120\""),
        "{t}"
    );
    // r5 #9: a registered record is kept although the lease file lacks it
    // (an empty or partial snapshot can only add); dnsmasq's del removes it.
    assert!(t.contains("tablet.home.example.test. A 10.99.0.130"), "{t}");
    for gone in ["oldie", "nas.home", "thief"] {
        assert!(!t.contains(gone), "{gone}:\n{t}");
    }
    // An r1-era hook (rolled back to): its rules apply.
    let r1_hook = "#!/bin/sh\nDOMAIN=\"home.example.test\"\nNAMES_FILE=\"/var/lib/unbound/panoptikon/dhcp-dynamic.conf\"\nREGISTER_DYNAMIC=1\nPROTECTED_NAMES=\" \"\nPROTECTED_IPS=\" 10.99.0.1 \"\nLAN_NET=174260224\nLAN_MASK=4294967040\n";
    std::fs::write(root.join("usr/local/lib/panoptikon-gw/dhcp-event"), r1_hook).unwrap();
    let st = gw()
        .args(["dhcp-names", "rebuild", "--root"])
        .arg(root)
        .status()
        .unwrap();
    assert!(st.success());
    let t = names_of(root);
    assert!(
        t.contains("nas.home.example.test. A 10.99.0.141"),
        "r1 did not protect nas:\n{t}"
    );
    // r5 #10: DHCP removed (no hook in the active generation): the runtime
    // names are emptied, not left resolving.
    std::fs::remove_file(root.join("usr/local/lib/panoptikon-gw/dhcp-event")).unwrap();
    let st = gw()
        .args(["dhcp-names", "rebuild", "--root"])
        .arg(root)
        .status()
        .unwrap();
    assert!(st.success());
    assert!(!names_of(root).contains("local-data"), "{}", names_of(root));
    assert!(
        t.contains("local-data-ptr: \"10.99.0.120 laptop.home.example.test.\""),
        "{t}"
    );
}

/// r4 #3: an incomplete lease file (dnsmasq mid-rewrite) is never published.
#[test]
fn dhcp_names_never_publish_a_partial_lease_file() {
    let files = rendered();
    let tmp = dhcp_root(&files, None);
    let root = tmp.path();
    let before = "server:\n\tlocal-data: \"laptop.home.example.test. A 10.99.0.120\"\n";
    std::fs::write(
        root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf"),
        before,
    )
    .unwrap();
    std::fs::write(
        root.join("var/lib/misc/dnsmasq.leases"),
        "1999999999 aa:bb:cc:00:06:09 10.99.0.1",
    )
    .unwrap();
    let st = gw()
        .args(["dhcp-names", "rebuild", "--root"])
        .arg(root)
        .status()
        .unwrap();
    assert!(
        !st.success(),
        "a lease file without a complete last line is refused"
    );
    assert_eq!(names_of(root), before);
}

/// r4 #2 and #4: settle never blocks (busy lock, stalled unbound-control),
/// and a failed reload is retried even when the file is unchanged.
#[test]
fn dhcp_names_settle_is_bounded_and_retries_reloads() {
    if !have("sleep") {
        eprintln!("SKIPPED dhcp_names_settle: sleep missing");
        return;
    }
    let files = rendered();
    let tmp = dhcp_root(&files, None);
    let root = tmp.path();
    std::fs::write(root.join("var/lib/misc/dnsmasq.leases"), "").unwrap();
    std::fs::write(
        root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf"),
        "server:\n\tlocal-data: \"nas.home.example.test. A 10.99.0.150\"\n",
    )
    .unwrap();
    let bin = tempfile::tempdir().unwrap();
    let calls = bin.path().join("calls.log");
    let mode = bin.path().join("mode");
    std::fs::write(&mode, "fail").unwrap();
    let path = stub_bin(
        bin.path(),
        &[
            (
                "unbound-control",
                format!(
                    "#!/bin/sh\necho \"unbound-control $*\" >> {c}\ncase \"$(cat {m})\" in fail) exit 1;; stall) exec sleep 120;; esac\nexit 0\n",
                    c = calls.display(),
                    m = mode.display()
                ),
            ),
            ("systemd-run", format!("#!/bin/sh\necho \"systemd-run $*\" >> {}\n", calls.display())),
        ],
    );
    // Allow two 10 s command deadlines (reload and follow-up), the 5 s
    // lock deadline and scheduling slack for the process and stub commands.
    let settle_limit = std::time::Duration::from_secs(2 * 10 + 5 + 30);
    let settle = || {
        let mut cmd = gw();
        cmd.args(["dhcp-names", "settle", "--root"])
            .arg(root)
            .env("PATH", &path);
        panoptikon_gw::dhcpnames::run_bounded(&mut cmd, settle_limit).unwrap()
    };
    // Reload fails: the file is repaired, a reload stays owed, a retry is scheduled.
    assert!(settle());
    assert!(!names_of(root).contains("nas.home"));
    assert!(root.join(panoptikon_gw::dhcpnames::RELOAD_PENDING).exists());
    // Unchanged file, reload works now: the owed reload happens.
    std::fs::write(&mode, "ok").unwrap();
    std::fs::write(&calls, "").unwrap();
    assert!(settle());
    assert!(std::fs::read_to_string(&calls)
        .unwrap()
        .contains("unbound-control -q reload"));
    assert!(!root.join(panoptikon_gw::dhcpnames::RELOAD_PENDING).exists());
    // A stalled unbound-control is killed after 10 s; settle returns.
    std::fs::write(
        root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf"),
        "server:\n\tlocal-data: \"nas.home.example.test. A 10.99.0.150\"\n",
    )
    .unwrap();
    std::fs::write(&mode, "stall").unwrap();
    let started = std::time::Instant::now();
    assert!(
        settle(),
        "stalled reload failed to settle after {:?} (watchdog {settle_limit:?})",
        started.elapsed()
    );
    assert!(root.join(panoptikon_gw::dhcpnames::RELOAD_PENDING).exists());
    // Busy DHCP lock: a follow-up is scheduled, settle succeeds at once.
    std::fs::write(&calls, "").unwrap();
    let lockp = root.join("run/panoptikon-gw-dhcp-names.lock");
    std::fs::create_dir_all(lockp.parent().unwrap()).unwrap();
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lockp)
        .unwrap();
    held.lock().unwrap();
    let started = std::time::Instant::now();
    assert!(
        settle(),
        "busy lock failed to settle after {:?} (watchdog {settle_limit:?})",
        started.elapsed()
    );
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(
        !log.contains("unbound-control") && log.contains("--unit=panoptikon-gw-dhcp-settle"),
        "{log}"
    );
}

/// r5 #7: the hook's unbound-control calls are bounded, so a hung event
/// cannot hold the DHCP lock indefinitely.
#[test]
fn dhcp_event_control_calls_are_bounded() {
    let files = rendered();
    let hook = content(&files, "usr/local/lib/panoptikon-gw/dhcp-event");
    let calls = hook
        .lines()
        .filter(|l| l.contains("unbound-control"))
        .count();
    let bounded = hook
        .lines()
        .filter(|l| l.contains("timeout 10 unbound-control"))
        .count();
    assert!(
        calls > 0 && calls == bounded,
        "{calls} calls, {bounded} bounded"
    );
}

/// r5 #8: every follow-up uses its own transient unit name, so a running
/// follow-up can arm the next one.
#[test]
fn dhcp_names_follow_ups_use_distinct_units() {
    let files = rendered();
    let tmp = dhcp_root(&files, None);
    let root = tmp.path();
    std::fs::write(root.join("var/lib/misc/dnsmasq.leases"), "").unwrap();
    let bin = tempfile::tempdir().unwrap();
    let calls = bin.path().join("calls.log");
    let path = stub_bin(
        bin.path(),
        &[
            ("unbound-control", "#!/bin/sh\nexit 1\n".to_string()),
            (
                "systemd-run",
                format!("#!/bin/sh\necho \"$*\" >> {}\n", calls.display()),
            ),
        ],
    );
    for _ in 0..3 {
        std::fs::write(
            root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf"),
            "server:\n\tlocal-data: \"nas.home.example.test. A 10.99.0.150\"\n",
        )
        .unwrap();
        let st = gw()
            .args(["dhcp-names", "settle", "--root"])
            .arg(root)
            .env("PATH", &path)
            .status()
            .unwrap();
        assert!(st.success());
    }
    // r6 #2: a new chain (`--first`, from the next apply or a rollback)
    // must not reuse the name of a unit that may still be loaded.
    for _ in 0..2 {
        std::fs::write(
            root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf"),
            "server:\n\tlocal-data: \"nas.home.example.test. A 10.99.0.150\"\n",
        )
        .unwrap();
        let st = gw()
            .args(["dhcp-names", "settle", "--first", "--root"])
            .arg(root)
            .env("PATH", &path)
            .status()
            .unwrap();
        assert!(st.success());
    }
    let log = std::fs::read_to_string(&calls).unwrap();
    let units: Vec<&str> = log
        .split_whitespace()
        .filter_map(|w| w.strip_prefix("--unit="))
        .collect();
    assert_eq!(units.len(), 5, "{log}");
    for n in 1..=3 {
        assert!(
            units[n - 1].starts_with(&format!("panoptikon-gw-dhcp-settle-{n}-")),
            "{log}"
        );
    }
    let distinct: std::collections::BTreeSet<&str> = units.iter().copied().collect();
    assert_eq!(distinct.len(), units.len(), "unit names reused:\n{log}");
}

/// r6 #3: a refused apply has no side effects at all: no state, lock,
/// generation, link or unit (bootstrap runs only after the clean-host check).
#[cfg(unix)]
#[test]
fn refused_apply_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let (a, _) = trees(tmp.path());
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(root.join(NFT), "stock ruleset\n").unwrap();
    let before = snapshot(&root);
    let out = gw()
        .args(["apply", "--foreground", "--confirm-timeout", "30", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&a)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("etc/nftables.conf"));
    assert_eq!(snapshot(&root), before);
}

/// Every path under `root` with its symlink target or content.
fn snapshot(root: &Path) -> Vec<(String, String)> {
    let mut v = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            let m = std::fs::symlink_metadata(&p).unwrap();
            let what = if m.file_type().is_symlink() {
                format!("-> {}", std::fs::read_link(&p).unwrap().display())
            } else if m.is_dir() {
                stack.push(p.clone());
                "dir".into()
            } else {
                String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned()
            };
            v.push((rel, what));
        }
    }
    v.sort();
    v
}

/// r6 #1: a rebuild that changes the runtime file leaves a reload owed, so
/// the settle after the service actions reloads unbound even when unbound
/// itself was not restarted (only `dhcp-event` changed, or DHCP removed).
/// With DHCP removed, the rebuild still takes the DHCP lock.
#[test]
fn dhcp_names_changes_always_reach_unbound() {
    let files = rendered();
    let tmp = dhcp_root(&files, None);
    let root = tmp.path();
    let names = root.join("var/lib/unbound/panoptikon/dhcp-dynamic.conf");
    let bin = tempfile::tempdir().unwrap();
    let calls = bin.path().join("calls.log");
    let path = stub_bin(
        bin.path(),
        &[
            (
                "unbound-control",
                format!(
                    "#!/bin/sh\necho \"unbound-control $*\" >> {}\n",
                    calls.display()
                ),
            ),
            ("systemd-run", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let run = |args: &[&str]| {
        gw().args(["dhcp-names"])
            .args(args)
            .arg("--root")
            .arg(root)
            .env("PATH", &path)
            .status()
            .unwrap()
    };
    let reloads = || {
        std::fs::read_to_string(&calls)
            .unwrap_or_default()
            .matches("-q reload")
            .count()
    };
    // Hook present: a lease the file lacks (e.g. register_dhcp turned on).
    std::fs::write(
        root.join("var/lib/misc/dnsmasq.leases"),
        format!(
            "{} 02:00:00:00:00:51 10.99.0.120 laptop *\n",
            epoch_now() + 3600
        ),
    )
    .unwrap();
    std::fs::write(&names, "").unwrap();
    assert!(run(&["rebuild"]).success()); // apply's config step
    assert!(names_of(root).contains("laptop"));
    assert!(run(&["settle", "--first"]).success()); // after the services
    assert_eq!(reloads(), 1, "the rebuilt names were never loaded");

    // DHCP removed: the hook is gone through `active`.
    std::fs::remove_file(root.join("usr/local/lib/panoptikon-gw/dhcp-event")).unwrap();
    let lockp = root.join("run/panoptikon-gw-dhcp-names.lock");
    std::fs::create_dir_all(lockp.parent().unwrap()).unwrap();
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lockp)
        .unwrap();
    held.lock().unwrap();
    let st = run(&["rebuild"]);
    assert_eq!(st.code(), Some(75), "an in-flight event holds the lock");
    assert!(
        names_of(root).contains("laptop"),
        "written without the lock"
    );
    drop(held);
    assert!(run(&["rebuild"]).success());
    assert!(!names_of(root).contains("local-data"));
    assert!(run(&["settle", "--first"]).success());
    assert_eq!(reloads(), 2, "the emptied names were never loaded");
}

/// Overlay fixture edited as JSON (so the test compiles without the field).
fn overlay_with(edit: impl FnOnce(&mut serde_json::Value)) -> Result<Overlay, String> {
    let mut v: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("tests/fixtures/overlay.json")).unwrap(),
    )
    .unwrap();
    edit(&mut v);
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// LAN monitor: rendered from `host.lan_monitor.targets`, absent without it.
#[test]
fn lan_monitor_is_rendered_from_the_overlay() {
    let files = rendered();
    let conf = content(&files, "etc/panoptikon-gw/lan-monitor.conf");
    for line in [
        "IFACE=\"ens19\"",
        "TARGETS=\"10.99.0.21 10.99.0.22 10.99.0.23\"",
        "LOSS_DOWN=20",
        "RTT_WARN_MS=50",
        "RTT_DOWN_MS=300",
        "CONSECUTIVE=3",
        // The same alert command as the WAN monitor.
        "ALERT_CMD='logger -t gw-alert'",
    ] {
        assert!(conf.lines().any(|l| l == line), "{line}\n{conf}");
    }
    assert!(content(&files, "usr/local/lib/panoptikon-gw/lan-monitor").starts_with("#!/bin/sh\n"));
    let timer = content(&files, "etc/systemd/system/panoptikon-gw-lan-monitor.timer");
    assert!(timer.contains("OnUnitActiveSec=30s"), "{timer}");
    let service = content(
        &files,
        "etc/systemd/system/panoptikon-gw-lan-monitor.service",
    );
    assert!(service.contains("ExecStart=/usr/local/lib/panoptikon-gw/lan-monitor"));
    assert!(content(&files, "MANIFEST.json").contains("\"panoptikon-gw-lan-monitor.timer\""));

    let none = overlay_with(|v| {
        v["host"].as_object_mut().unwrap().remove("lan_monitor");
    })
    .unwrap();
    let files = render::render(&import_fixture(), Some(&none)).unwrap();
    assert!(!files.iter().any(|f| f.path.contains("lan-monitor")));
    assert!(!content(&files, "MANIFEST.json").contains("lan-monitor"));
    let files = render::render(&import_fixture(), None).unwrap();
    assert!(!files.iter().any(|f| f.path.contains("lan-monitor")));
}

#[test]
fn lan_monitor_targets_are_checked() {
    let bad = |targets: serde_json::Value, consecutive: Option<u8>| -> String {
        let o = overlay_with(|v| {
            v["host"]["lan_monitor"]["targets"] = targets;
            if let Some(n) = consecutive {
                v["host"]["lan_monitor"]["consecutive"] = n.into();
            }
        })
        .unwrap();
        match render::render(&import_fixture(), Some(&o)) {
            Ok(_) => panic!("accepted"),
            Err(i) => i.report(),
        }
    };
    let ok = serde_json::json!(["10.99.0.21"]);
    for (targets, what) in [
        (serde_json::json!(["10.98.0.21"]), "10.98.0.21"),
        (serde_json::json!(["10.99.0.1"]), "10.99.0.1"),
        (serde_json::json!(["10.99.0.0"]), "10.99.0.0"),
        (serde_json::json!(["10.99.0.255"]), "10.99.0.255"),
        (
            serde_json::json!(["10.99.0.21", "10.99.0.21"]),
            "10.99.0.21",
        ),
        (
            serde_json::json!((1..=9)
                .map(|n| format!("10.99.0.{}", 30 + n))
                .collect::<Vec<_>>()),
            "at most 8",
        ),
    ] {
        let r = bad(targets.clone(), None);
        assert!(
            r.contains("host.lan_monitor") && r.contains(what),
            "{targets}: {r}"
        );
    }
    let r = bad(ok.clone(), Some(0));
    assert!(r.contains("host.lan_monitor.consecutive"), "{r}");
    assert!(
        overlay_with(|v| v["host"]["lan_monitor"]["targets"] = serde_json::json!(["x"])).is_err()
    );
}

#[test]
fn lan_monitor_behaviour() {
    if !["sh", "sed", "mktemp", "timeout", "date", "sleep"]
        .iter()
        .all(|t| have(t))
    {
        eprintln!("SKIPPED lan_monitor_behaviour: tools missing");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let state = dir.join("state/lan-monitor.json");
    let conf = dir.join("lan-monitor.conf");
    let alerts = dir.join("alerts.log");
    std::fs::write(
        &conf,
        content(&files, "etc/panoptikon-gw/lan-monitor.conf").replace(
            "ALERT_CMD='logger -t gw-alert'",
            &format!(
                "ALERT_CMD='echo \"$0|$1|$2|$3|$4|$5|$6\" >> {}'",
                alerts.display()
            ),
        ),
    )
    .unwrap();
    let script = content(&files, "usr/local/lib/panoptikon-gw/lan-monitor")
        .replace(
            "CONF=\"/etc/panoptikon-gw/lan-monitor.conf\"",
            &format!("CONF=\"{}\"", conf.display()),
        )
        .replace(
            "STATE_FILE=\"/var/lib/panoptikon-gw/lan-monitor.json\"",
            &format!("STATE_FILE=\"{}\"", state.display()),
        );
    let script_path = dir.join("lan-monitor");
    std::fs::write(&script_path, script).unwrap();
    let modes = dir.join("modes");
    std::fs::create_dir(&modes).unwrap();
    let pings = dir.join("pings.log");
    let path = stub_bin(
        dir,
        &[
            (
                "ping",
                format!(
                    "#!/bin/sh\necho \"$*\" >> {log}\nfor a; do t=$a; done\ncase \"$(cat {m}/$t)\" in\n stall) sleep 2; echo '10 packets transmitted, 10 received, 0% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 0.3/0.5/0.9/0.1 ms' ;;\n ok) echo '10 packets transmitted, 10 received, 0% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 0.3/0.5/0.9/0.1 ms' ;;\n slow) echo '10 packets transmitted, 10 received, 0% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 40.1/120.4/300.3/2.0 ms' ;;\n crawl) echo '10 packets transmitted, 10 received, 0% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 300.1/350.4/400.3/2.0 ms' ;;\n *) echo '10 packets transmitted, 0 received, 100% packet loss, time 4504ms'; exit 1 ;;\nesac\n",
                    log = pings.display(),
                    m = modes.display()
                ),
            ),
            ("logger", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let ips = ["10.99.0.21", "10.99.0.22", "10.99.0.23"];
    let run = |m: [&str; 3]| -> serde_json::Value {
        for (ip, mode) in ips.iter().zip(m) {
            std::fs::write(modes.join(ip), mode).unwrap();
        }
        let st = Command::new("sh")
            .arg(&script_path)
            .env("PATH", &path)
            .env("TMPDIR", dir)
            .status()
            .unwrap();
        assert!(st.success());
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap()
    };
    // First round sets the state; every target is reported.
    let v = run(["ok", "ok", "ok"]);
    assert_eq!(v["state"], "up");
    assert_eq!(v["interface"], "ens19");
    let t = v["targets"].as_array().unwrap();
    assert_eq!(t.len(), 3);
    assert_eq!(t[1]["ip"], "10.99.0.22");
    assert_eq!(t[1]["state"], "up");
    assert!(std::fs::read_to_string(&pings)
        .unwrap()
        .lines()
        .all(|l| l.contains("-I ens19")));
    // Targets are probed in parallel: three 2-s probes take one round.
    let t0 = std::time::Instant::now();
    assert_eq!(run(["stall", "stall", "stall"])["state"], "up");
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        t0.elapsed()
    );
    // One slow host (avg 120 ms >= 50): degraded after 3 rounds, naming it.
    assert_eq!(run(["ok", "slow", "ok"])["pending_state"], "degraded");
    assert_eq!(run(["ok", "slow", "ok"])["state"], "up");
    let v = run(["ok", "slow", "ok"]);
    assert_eq!(v["state"], "degraded");
    assert_eq!(v["targets"][1]["state"], "degraded");
    assert_eq!(v["targets"][1]["rtt_avg_ms"], 120);
    assert_eq!(v["targets"][0]["state"], "up");
    // Whole segment slow (>= 300 ms) or gone: down, naming every target.
    for _ in 0..2 {
        assert_eq!(run(["crawl", "dead", "crawl"])["state"], "degraded");
    }
    let v = run(["crawl", "dead", "crawl"]);
    assert_eq!(v["state"], "down");
    assert_eq!(v["loss_percent"], 100);
    for _ in 0..3 {
        run(["ok", "ok", "ok"]);
    }
    let log = std::fs::read_to_string(&alerts).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert_eq!(
        lines[0],
        "lan-monitor|up|degraded|0|120|10.99.0.22 (degraded, 0% loss, 120 ms)|Home LAN degraded (was up): 10.99.0.22 (degraded, 0% loss, 120 ms)"
    );
    assert!(
        lines[1].starts_with("lan-monitor|degraded|down|100|"),
        "{log}"
    );
    assert!(
        lines[1].contains("|Home LAN down (was degraded): 10.99.0.21 (down, 0% loss, 350 ms), 10.99.0.22 (down, 100% loss, 0 ms), 10.99.0.23 (down, 0% loss, 350 ms)"),
        "{log}"
    );
    assert_eq!(
        lines[2],
        "lan-monitor|down|up|0|0||Home LAN up (was down): all 3 targets answer"
    );
}

// ------------------------------------------------------------------ management API, zones

#[test]
fn management_api_zones_and_drop_logging() {
    use panoptikon_gw::model::{DnsZone, ZoneKind};
    use panoptikon_gw::validate::{self as v, Status};

    let files = rendered();
    let nft = content(&files, "etc/nftables.conf");
    let api_line = nft
        .lines()
        .find(|l| l.contains("tcp dport 8443"))
        .expect("API accept rule");
    assert!(
        api_line.contains("iifname \"ens19\" ip saddr { 10.99.0.10 } ip daddr 10.99.0.1"),
        "LAN only, Controller only: {api_line}"
    );
    assert_eq!(nft.matches("log prefix \"pgw-drop \"").count(), 2);
    let unit = content(&files, "etc/systemd/system/panoptikon-gw-api.service");
    for want in [
        "User=panoptikon-gw-api",
        "NoNewPrivileges=yes",
        "CapabilityBoundingSet=\n",
        "ProtectSystem=strict",
        "PrivateTmp=yes",
        "BindsTo=nftables.service",
        "--listen 10.99.0.1:8443",
        "--allow-cn panoptikon-controller",
    ] {
        assert!(unit.contains(want), "api unit lacks {want:?}");
    }
    let sock = content(&files, "etc/systemd/system/panoptikon-gw-priv.socket");
    assert!(sock.contains("SocketMode=0660") && sock.contains("SocketGroup=panoptikon-gw-api"));
    assert!(sock.contains("Accept=yes"));
    let helper = content(&files, "etc/systemd/system/panoptikon-gw-priv@.service");
    assert!(helper.contains("ExecStart=/usr/local/sbin/panoptikon-gw _priv"));
    assert!(content(&files, "etc/tmpfiles.d/panoptikon-gw.conf")
        .contains("d /var/lib/panoptikon-gw/store 0750 root panoptikon-gw-api -"));

    // Without a management section: no API files, no API rule.
    let plain = render::render(&import_fixture(), None).unwrap();
    assert!(!plain
        .iter()
        .any(|f| f.path.contains("panoptikon-gw-api") || f.path.contains("sysusers")));
    assert!(!content(&plain, "etc/nftables.conf").contains("8443"));

    // Drop logging can be turned off.
    let mut quiet = merged_fixture();
    quiet.firewall.log_drops = false;
    let f = render::render(&quiet, None).unwrap();
    assert!(!content(&f, "etc/nftables.conf").contains("pgw-drop"));

    // Structured zones render as unbound local zones.
    let mut z = merged_fixture();
    z.dns.zones = vec![
        DnsZone {
            name: "apps.example.test".into(),
            kind: ZoneKind::Redirect,
            ips: vec!["10.99.0.40".parse().unwrap()],
            description: Some("ingress".into()),
        },
        DnsZone {
            name: "direct.apps.example.test".into(),
            kind: ZoneKind::CarveOut,
            ips: vec![],
            description: None,
        },
        DnsZone {
            name: "nas.example.test".into(),
            kind: ZoneKind::SingleName,
            ips: vec!["10.99.0.41".parse().unwrap()],
            description: None,
        },
    ];
    let f = render::render(&z, None).unwrap();
    let u = content(&f, "etc/unbound/unbound.conf.d/panoptikon.conf");
    assert!(u.contains(
        "\tlocal-zone: \"apps.example.test.\" redirect\n\tlocal-data: \"apps.example.test. A 10.99.0.40\"\n"
    ));
    assert!(u.contains("\tlocal-zone: \"direct.apps.example.test.\" transparent\n"));
    assert!(u.contains(
        "\tlocal-zone: \"nas.example.test.\" typetransparent\n\tlocal-data: \"nas.example.test. A 10.99.0.41\"\n"
    ));
    if have("unbound-checkconf") {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("r");
        render::write_tree(&f, &out).unwrap();
        for o in v::validate(&out).unwrap() {
            if o.name == "unbound" {
                assert!(!matches!(o.status, Status::Fail(_)), "{}", o.line());
            }
        }
    }

    // Bad zones and bad management settings are refused.
    let refused = |s: &DesiredState, needle: &str| {
        let i = render::render(s, None).expect_err("must be refused");
        assert!(
            i.errors.iter().any(|e| e.contains(needle)),
            "{needle}: {}",
            i.report()
        );
    };
    let mut bad = z.clone();
    bad.dns.zones[2].ips.clear();
    refused(&bad, "needs at least one IP");
    let mut bad = z.clone();
    bad.dns.zones.remove(0);
    refused(&bad, "carve-out must be below a redirect zone");
    let mut bad = z.clone();
    bad.dns.zones[0].name = "lab.example.test".into();
    bad.dns.zones.remove(1);
    refused(&bad, "custom options");
    let mut bad = merged_fixture();
    {
        let api = bad.management.as_mut().unwrap().api.as_mut().unwrap();
        api.controller_ips = vec!["198.51.100.1".parse().unwrap()];
    }
    refused(&bad, "controller_ips");
    let mut bad = merged_fixture();
    bad.management
        .as_mut()
        .unwrap()
        .api
        .as_mut()
        .unwrap()
        .allowed_client_cns = vec!["bad cn".into()];
    refused(&bad, "allowed_client_cns");
    let mut bad = merged_fixture();
    bad.management.as_mut().unwrap().api.as_mut().unwrap().port = 53;
    refused(&bad, "management.api.port");
    let mut bad = merged_fixture();
    bad.management
        .as_mut()
        .unwrap()
        .api
        .as_mut()
        .unwrap()
        .listen = Some("10.99.0.2".parse().unwrap());
    refused(&bad, "management.api.listen");
}

/// Review r2 of #945, finding 4: whatever the alert command prints never
/// reaches the WAN monitor's stdout/stderr (the remotely readable journal).
#[test]
fn r2_alert_output_never_reaches_the_monitor_journal() {
    if !["sh", "sed", "awk", "mktemp", "timeout", "date"]
        .iter()
        .all(|t| have(t))
    {
        eprintln!("SKIPPED: tools missing");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let state = dir.join("state/wan-monitor.json");
    let conf = dir.join("wan-monitor.conf");
    let marker = dir.join("alert-ran");
    let rendered_conf = content(&files, "etc/panoptikon-gw/wan-monitor.conf")
        .replace(
            "ALERT_CMD='logger -t gw-alert'",
            &format!(
                "ALERT_CMD='echo LEAK-STDOUT-T0K3N; echo LEAK-STDERR-T0K3N >&2; touch {}'",
                marker.display()
            ),
        )
        .replace("\nCONSECUTIVE=3\n", "\nCONSECUTIVE=1\n");
    std::fs::write(&conf, rendered_conf).unwrap();
    let script = content(&files, "usr/local/lib/panoptikon-gw/wan-monitor")
        .replace(
            "CONF=\"/etc/panoptikon-gw/wan-monitor.conf\"",
            &format!("CONF=\"{}\"", conf.display()),
        )
        .replace(
            "STATE_FILE=\"/var/lib/panoptikon-gw/wan-monitor.json\"",
            &format!("STATE_FILE=\"{}\"", state.display()),
        );
    let script_path = dir.join("wan-monitor");
    std::fs::write(&script_path, script).unwrap();
    let mode = dir.join("mode");
    let path = stub_bin(
        dir,
        &[
            (
                "ping",
                format!(
                    "#!/bin/sh\ncase \"$(cat {})\" in\n ok) echo '10 packets transmitted, 10 received, 0% packet loss, time 4504ms'; echo 'rtt min/avg/max/mdev = 9.1/12.7/20.3/2.0 ms' ;;\n *) echo '10 packets transmitted, 0 received, 100% packet loss, time 4504ms'; exit 1 ;;\nesac\n",
                    mode.display()
                ),
            ),
            ("ip", "#!/bin/sh\nexit 0\n".to_string()),
            ("logger", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let run = |m: &str| {
        std::fs::write(&mode, m).unwrap();
        let out = Command::new("sh")
            .arg(&script_path)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(out.status.success());
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    run("ok");
    let out = run("dead");
    assert!(marker.exists(), "the alert command ran");
    assert!(
        !out.contains("T0K3N"),
        "alert output reached the journal: {out}"
    );
}

/// UI-B (#948): pppd hooks record the PPP session start for the API.
#[test]
fn wan_session_hooks() {
    let files = rendered();
    let up = content(&files, "etc/ppp/ip-up.d/40-panoptikon-wan-up");
    let down = content(&files, "etc/ppp/ip-down.d/40-panoptikon-wan-up");
    assert!(up.contains("[ \"${PPP_IFACE:-}\" = \"ppp0\" ] || exit 0"));
    assert!(up.contains("mv -f \"$tmp\" /run/panoptikon-gw/wan-up"));
    assert!(down.contains("rm -f /run/panoptikon-gw/wan-up"));
    if have("sh") {
        for f in [
            "etc/ppp/ip-up.d/40-panoptikon-wan-up",
            "etc/ppp/ip-down.d/40-panoptikon-wan-up",
        ] {
            let st = Command::new("sh")
                .args(["-n", "-c", content(&files, f)])
                .status()
                .unwrap();
            assert!(st.success(), "{f}");
        }
    }
}

/// Production finding: an apply that changes only DNS data (a host override)
/// must reload unbound in place, keeping its cache, never restart it (port 53
/// would go away and the cache would be cold). Reservation-only changes reload
/// dnsmasq. Checked on the action plan of a scratch-root apply.
#[cfg(unix)]
#[test]
fn apply_reloads_unbound_and_dnsmasq_without_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let render_to = |state: &DesiredState, o: Option<&Overlay>, name: &str| {
        let dir = tmp.path().join(name);
        render::write_tree(&render::render(state, o).unwrap(), &dir).unwrap();
        dir
    };
    let apply = |tree: &Path| -> String {
        let child = gw()
            .args(["apply", "--foreground", "--confirm-timeout", "30", "--root"])
            .arg(&root)
            .arg("--rendered")
            .arg(tree)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let _n = wait_pending(&root);
        confirm_ok(&root);
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let base = import_fixture();
    let first = apply(&render_to(&base, None, "a"));
    // First install: unbound's listening config appears, so it restarts.
    assert!(
        first.contains("would run: systemctl restart unbound.service"),
        "{first}"
    );

    // A host override change: reload with cache, no restart.
    let mut more = base.clone();
    more.dns
        .host_overrides
        .push(panoptikon_gw::model::HostOverride {
            host: "newhost".into(),
            domain: "home.example.test".into(),
            ips: vec!["10.99.0.77".parse().unwrap()],
            description: None,
            aliases: vec![],
        });
    more.dns.host_overrides.sort_by_key(|h| h.fqdn());
    let second = apply(&render_to(&more, None, "b"));
    assert!(
        second.contains("unbound-control reload_keep_cache"),
        "{second}"
    );
    assert!(
        !second.contains("would run: systemctl restart unbound.service"),
        "{second}"
    );
    assert!(!second.contains("dnsmasq"), "{second}");
    assert!(
        std::fs::read_to_string(root.join("etc/unbound/unbound.conf.d/panoptikon.conf"))
            .unwrap()
            .contains("newhost.home.example.test. A 10.99.0.77")
    );

    // Reservation-only change: dnsmasq reload-or-restart (SIGHUP), unbound reload.
    let o: Overlay = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "dhcp": {"extra_reservations": [
            {"mac": "aa:bb:cc:00:03:01", "ip": "10.99.0.15", "hostname": "pinned"}
        ]}
    }))
    .unwrap();
    let third = apply(&render_to(&more, Some(&o), "c"));
    assert!(
        third.contains("then exec systemctl reload-or-restart dnsmasq.service"),
        "{third}"
    );
    assert!(
        !third.contains("then exec systemctl restart dnsmasq.service"),
        "{third}"
    );
    assert!(
        !third.contains("would run: systemctl restart unbound.service"),
        "{third}"
    );
}

#[test]
fn hostname_hosts_and_socket_buffers() {
    let files = rendered();
    assert!(content(&files, "etc/hostname").ends_with("do not edit\ngw\n"));
    let hosts = content(&files, "etc/hosts");
    assert!(hosts.contains("\n127.0.0.1\tlocalhost\n"));
    assert!(hosts.contains("\n10.99.0.1\tgw.home.example.test\tgw\n"));
    assert!(
        content(&files, "etc/cloud/cloud.cfg.d/99-panoptikon-gw.cfg")
            .contains("preserve_hostname: true")
    );
    // Overlay host name replaces the pfSense one, DNS name included.
    let o: Overlay = serde_json::from_value(serde_json::json!({
        "schema_version": 1, "host": {"hostname": "Panoptikon-GW"}
    }))
    .unwrap();
    let f2 = render::render(&import_fixture(), Some(&o)).unwrap();
    assert!(content(&f2, "etc/hostname").ends_with("\npanoptikon-gw\n"));
    assert!(content(&f2, "etc/unbound/unbound.conf.d/panoptikon.conf")
        .contains("local-data: \"panoptikon-gw.home.example.test. A 10.99.0.1\""));
    let bad: Overlay = serde_json::from_value(serde_json::json!({
        "schema_version": 1, "host": {"hostname": "bad_name"}
    }))
    .unwrap();
    assert!(render::render(&import_fixture(), Some(&bad)).is_err());
    // unbound socket buffers fit the sysctl limits (no "not granted" warning).
    let unbound = content(&files, "etc/unbound/unbound.conf.d/panoptikon.conf");
    let sysctl = content(&files, "etc/sysctl.d/90-panoptikon-gw.conf");
    for (opt, key) in [
        ("so-rcvbuf", "net.core.rmem_max"),
        ("so-sndbuf", "net.core.wmem_max"),
    ] {
        assert!(unbound.contains(&format!("\t{opt}: 4194304\n")), "{opt}");
        assert!(sysctl.contains(&format!("\n{key} = 4194304\n")), "{key}");
    }
}

/// #1017 lab: a bootstrap under umask 077 left the store root-only and the
/// API (group panoptikon-gw-api) could not read its own generations. The
/// store sets its modes itself: directories 0750, files 0640, both in the
/// API group, whatever the caller's umask.
#[test]
fn store_modes_do_not_follow_the_umask() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let gw_root = tmp.path().join("gw_root");
    std::fs::create_dir_all(gw_root.join("etc")).unwrap();
    let gid = std::fs::metadata(tmp.path()).unwrap().gid();
    std::fs::write(
        gw_root.join("etc/group"),
        format!("{}:x:{gid}:\n", render::API_USER),
    )
    .unwrap();
    let state = gw_root.parent().unwrap().join("state.json");
    std::fs::copy(root().join("tests/golden/desired-state.json"), &state).unwrap();
    let gw_bin = env!("CARGO_BIN_EXE_panoptikon-gw");
    for args in [
        format!(
            "apply-state --state {} --root {} --confirm-timeout 60",
            state.display(),
            gw_root.display()
        ),
        format!("confirm --root {}", gw_root.display()),
    ] {
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!("umask 077; exec {gw_bin} {args}"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if args.starts_with("apply-state") {
            // What an older binary or a root shell under 077 left behind:
            // the next store operation must repair it.
            let gens = gw_root
                .join(panoptikon_gw::store::STORE_REL)
                .join("generations");
            for e in std::fs::read_dir(&gens).unwrap().flatten() {
                std::fs::set_permissions(e.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            std::fs::set_permissions(&gens, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let store = gw_root.join(panoptikon_gw::store::STORE_REL);
    let mut seen = (0, 0);
    let mut stack = vec![store.clone()];
    while let Some(d) = stack.pop() {
        let m = std::fs::metadata(&d).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o750, "{}", d.display());
        assert_eq!(m.gid(), gid, "{}", d.display());
        seen.0 += 1;
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let m = std::fs::symlink_metadata(&p).unwrap();
            if m.is_dir() {
                if !name.starts_with('.') {
                    stack.push(p);
                }
            } else if m.is_file()
                && name != "lock"
                && !name.ends_with(".lock")
                && !name.starts_with('.')
            {
                assert_eq!(m.permissions().mode() & 0o777, 0o640, "{}", p.display());
                assert_eq!(m.gid(), gid, "{}", p.display());
                seen.1 += 1;
            }
        }
    }
    assert!(store.join("generations").is_dir());
    assert!(seen.0 >= 2 && seen.1 >= 2, "{seen:?}");
    let parent = std::fs::metadata(store.parent().unwrap()).unwrap();
    assert_eq!(parent.permissions().mode() & 0o055, 0o055);
}

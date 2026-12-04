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
    assert!(!dnsmasq.lines().any(|l| l.trim() == "no-ping"));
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
            "panoptikon-gw-ddns-force.timer",
            "panoptikon-gw-ddns.timer",
            "panoptikon-gw-wan-monitor.timer",
            "ppp@wan.service",
            "systemd-resolved.service",
            "unbound.service",
        ]
    );
    // Every rendered unit or timer that must be enabled exists.
    for u in units.iter().filter(|u| u.starts_with("panoptikon-gw")) {
        content(&files, &format!("etc/systemd/system/{u}"));
    }
    let nftc = content(&files, "etc/nftables.conf");
    assert!(nftc.contains("ip saddr 10.99.0.0/24 udp sport 500 udp dport 500 masquerade comment"));
    let dnsmasq = content(&files, "etc/dnsmasq.d/panoptikon-dhcp.conf");
    assert!(dnsmasq.contains("pings only before an OFFER"));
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

// ------------------------------------------------------------------ apply

fn apply_root_state(root: &Path) -> PathBuf {
    root.join("var/lib/panoptikon-gw/apply")
}

fn wait_for(cond: impl Fn() -> bool, what: &str) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

fn tree_text(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap_or_default()
}

#[test]
fn apply_confirm_rollback_and_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    render::write_tree(&rendered(), &b).unwrap();
    let dns = "etc/panoptikon-gw/dhcp-hosts";
    let a_dns = std::fs::read_to_string(a.join(dns)).unwrap();
    let b_dns = std::fs::read_to_string(b.join(dns)).unwrap();
    assert_ne!(a_dns, b_dns);
    let apply = |tree: &Path, timeout: &str| {
        gw().args([
            "apply",
            "--foreground",
            "--confirm-timeout",
            timeout,
            "--root",
        ])
        .arg(&root)
        .arg("--rendered")
        .arg(tree)
        .spawn()
        .unwrap()
    };
    let confirm = || {
        gw().args(["confirm", "--root"])
            .arg(&root)
            .output()
            .unwrap()
    };
    let current =
        || std::fs::read_to_string(apply_root_state(&root).join("current")).unwrap_or_default();

    // 1. First install, confirmed.
    let mut child = apply(&a, "30");
    wait_for(|| tree_text(&root, dns) == a_dns, "install of tree a");
    let out = confirm();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(child.wait().unwrap().success());
    assert_eq!(tree_text(&root, dns), a_dns);
    // Secret templates are never installed on the target.
    assert!(a.join("etc/ppp/chap-secrets.template").exists());
    assert!(!root.join("etc/ppp/chap-secrets.template").exists());
    assert!(!root
        .join("etc/panoptikon-gw/cloudflare-ddns.token.template")
        .exists());
    assert!(root.join("etc/tmpfiles.d/panoptikon-gw.conf").exists());
    let tx1 = current();

    // Nothing to do for the same tree.
    let st = apply(&a, "30").wait().unwrap();
    assert!(st.success());
    assert_eq!(current(), tx1);

    // 2. Second tree, no confirm: rolled back at the deadline.
    let mut child = apply(&b, "2");
    wait_for(|| tree_text(&root, dns) == b_dns, "install of tree b");
    let st = child.wait().unwrap();
    assert_eq!(
        st.code(),
        Some(1),
        "unconfirmed apply must report the rollback"
    );
    assert_eq!(tree_text(&root, dns), a_dns, "previous file restored");
    let late = confirm();
    assert!(
        !late.status.success(),
        "a confirm after the rollback must fail"
    );

    // 3. Watcher killed hard: the guard (ExecStopPost / backstop) restores.
    let mut child = apply(&b, "60");
    wait_for(|| tree_text(&root, dns) == b_dns, "install of tree b again");
    child.kill().unwrap();
    child.wait().unwrap();
    let tx = current();
    assert_ne!(tx, tx1);
    // Another apply is refused while the transaction is unresolved.
    let busy = gw()
        .args(["apply", "--foreground", "--confirm-timeout", "5", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&a)
        .output()
        .unwrap();
    assert_eq!(busy.status.code(), Some(2));
    let st = gw()
        .args(["_post", "--root"])
        .arg(&root)
        .args(["--tx", tx.trim()])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(tree_text(&root, dns), a_dns, "guard restored tree a");
    // The guard is idempotent (the backstop timer runs it again).
    let st = gw()
        .args(["_deadline", "--root"])
        .arg(&root)
        .args(["--tx", tx.trim()])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(tree_text(&root, dns), a_dns);

    // A tampered tree is refused before anything is touched.
    std::fs::write(b.join(dns), "tampered\n").unwrap();
    let out = gw()
        .args(["apply", "--foreground", "--confirm-timeout", "5", "--root"])
        .arg(&root)
        .arg("--rendered")
        .arg(&b)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(tree_text(&root, dns), a_dns);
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

/// r1 #7: runtime DHCP names that collide with configured names, addresses
/// or PTR owners are dropped before unbound loads them.
#[test]
fn dhcp_event_reconcile_drops_colliding_runtime_records() {
    if !["sh", "awk", "flock", "mktemp"].iter().all(|t| have(t)) {
        eprintln!("SKIPPED dhcp_event_reconcile: tools missing");
        return;
    }
    let files = rendered();
    let dropin = content(
        &files,
        "etc/systemd/system/unbound.service.d/10-panoptikon-gw.conf",
    );
    assert!(dropin.contains("ExecStartPre=-/bin/sh -c '[ ! -x /usr/local/lib/panoptikon-gw/dhcp-event ] || /usr/local/lib/panoptikon-gw/dhcp-event settle'"));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let names = dir.join("dhcp-dynamic.conf");
    std::fs::write(
        &names,
        "# runtime DHCP registrations, written by dhcp-event only\nserver:\n\
         \tlocal-data: \"laptop.home.example.test. A 10.99.0.120\"\n\
         \tlocal-data-ptr: \"10.99.0.120 laptop.home.example.test.\"\n\
         \tlocal-data: \"nas.home.example.test. A 10.99.0.123\"\n\
         \tlocal-data-ptr: \"10.99.0.123 nas.home.example.test.\"\n\
         \tlocal-data: \"guest.home.example.test. A 10.99.0.12\"\n\
         \tlocal-data: \"webclient.home.example.test. A 10.99.0.124\"\n\
         \tlocal-data-ptr: \"10.99.0.40 webclient.home.example.test.\"\n",
    )
    .unwrap();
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
    let path = stub_bin(
        dir,
        &[
            ("logger", "#!/bin/sh\nexit 0\n".to_string()),
            ("unbound-control", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let st = Command::new("sh")
        .arg(&script_path)
        .arg("reconcile")
        .env("PATH", &path)
        .status()
        .unwrap();
    assert!(st.success());
    let t = std::fs::read_to_string(&names).unwrap();
    // Kept: a free name on a free address.
    assert!(t.contains("laptop.home.example.test. A 10.99.0.120"), "{t}");
    assert!(t.contains("10.99.0.120 laptop.home.example.test."), "{t}");
    assert!(
        t.contains("webclient.home.example.test. A 10.99.0.124"),
        "{t}"
    );
    // Dropped: a configured name, a reserved address, a configured PTR owner.
    for gone in ["nas.home", "10.99.0.12\"", "10.99.0.40 "] {
        assert!(!t.contains(gone), "{gone} kept:\n{t}");
    }
    // An event with a now-configured name still cleans up its address.
    std::fs::write(
        &names,
        "server:\n\tlocal-data: \"oldname.home.example.test. A 10.99.0.125\"\n\tlocal-data-ptr: \"10.99.0.125 oldname.home.example.test.\"\n",
    )
    .unwrap();
    let st = Command::new("sh")
        .arg(&script_path)
        .args(["old", "aa:bb:cc:00:05:01", "10.99.0.125", "nas"])
        .env("PATH", &path)
        .status()
        .unwrap();
    assert!(st.success());
    let t = std::fs::read_to_string(&names).unwrap();
    assert!(!t.contains("10.99.0.125"), "{t}");
}

fn apply_state(root: &Path, id: &str) -> String {
    panoptikon_gw::apply::tx_state(root, id.trim())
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

/// r1 #1, #2, #3 and symlinks, on a scratch root.
#[test]
fn apply_state_machine_recovery_and_locking() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("etc")).unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    render::write_tree(&rendered(), &b).unwrap();
    let state_dir = root.join("var/lib/panoptikon-gw/apply");
    let current = || std::fs::read_to_string(state_dir.join("current")).unwrap_or_default();
    let confirm = |tx: Option<&str>| {
        let mut c = gw();
        c.args(["confirm", "--root"]).arg(&root);
        if let Some(t) = tx {
            c.args(["--tx", t]);
        }
        c.output().unwrap()
    };
    // resolv.conf starts as a symlink (systemd-resolved stub on Debian).
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        "../run/systemd/resolve/stub-resolv.conf",
        root.join("etc/resolv.conf"),
    )
    .unwrap();

    // Install tree a, confirm with the right id only.
    let mut child = start_apply(&root, &a, "30");
    wait_for(
        || apply_state(&root, &current()) == "installed",
        "installed",
    );
    let id = current();
    let wrong = confirm(Some("0-0"));
    assert!(
        !wrong.status.success(),
        "a confirm for another transaction must fail"
    );
    let ok = confirm(Some(id.trim()));
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(child.wait().unwrap().success());
    assert_eq!(apply_state(&root, &id), "confirmed");
    #[cfg(unix)]
    assert!(!std::fs::symlink_metadata(root.join("etc/resolv.conf"))
        .unwrap()
        .file_type()
        .is_symlink());

    // #2: confirm waits for the lock and is refused while installing.
    {
        let lock = panoptikon_gw::apply::lock(&root).unwrap();
        let mut waiting = gw()
            .args(["confirm", "--root"])
            .arg(&root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(
            waiting.try_wait().unwrap().is_none(),
            "confirm must wait for the lock"
        );
        drop(lock);
        waiting.wait().unwrap();
    }

    // #1: the apply process dies after installing tree b; boot recovery
    // rolls it back before the services start.
    let mut child = start_apply(&root, &b, "300");
    wait_for(
        || apply_state(&root, &current()) == "installed" && current() != id,
        "installed b",
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let id_b = current();
    std::fs::write(
        state_dir.join("tx").join(id_b.trim()).join("state"),
        "installing\n",
    )
    .unwrap();
    let refused = confirm(None);
    assert!(
        !refused.status.success(),
        "confirm while installing must fail"
    );
    // Same boot: the transaction's guards own it, recovery leaves it.
    let st = gw()
        .args(["_recover", "--root"])
        .arg(&root)
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(apply_state(&root, &id_b), "installing");
    // After a reboot (another boot id) recovery rolls it back.
    let st = gw()
        .args(["_recover", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_BOOT_ID", "a-later-boot")
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(apply_state(&root, &id_b), "rolled-back");
    assert_eq!(
        tree_text(&root, "etc/panoptikon-gw/wan-monitor.conf"),
        std::fs::read_to_string(a.join("etc/panoptikon-gw/wan-monitor.conf")).unwrap()
    );

    // #3: restoring the services fails: files are back, the transaction stays
    // rolling-back, and the next guard retries.
    let mut child = start_apply(&root, &b, "300");
    wait_for(
        || apply_state(&root, &current()) == "installed" && current() != id_b,
        "installed b again",
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let id_c = current();
    std::fs::write(root.join(".panoptikon-gw-fail-actions"), "").unwrap();
    let st = gw()
        .args(["_post", "--root"])
        .arg(&root)
        .args(["--tx", id_c.trim()])
        .status()
        .unwrap();
    assert!(!st.success(), "a failed rollback must report failure");
    assert_eq!(apply_state(&root, &id_c), "rolling-back");
    std::fs::remove_file(root.join(".panoptikon-gw-fail-actions")).unwrap();
    let st = gw()
        .args(["_deadline", "--root"])
        .arg(&root)
        .args(["--tx", id_c.trim()])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(apply_state(&root, &id_c), "rolled-back");

    // #1: a stale undecided transaction (guards gone, deadline long past)
    // does not block the next apply: it is rolled back first.
    let mut child = start_apply(&root, &b, "300");
    wait_for(
        || apply_state(&root, &current()) == "installed" && current() != id_c,
        "installed b once more",
    );
    child.kill().unwrap();
    child.wait().unwrap();
    let id_d = current();
    let txp = state_dir.join("tx").join(id_d.trim()).join("tx.json");
    let mut txv: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&txp).unwrap()).unwrap();
    txv["deadline"] = serde_json::json!(0);
    std::fs::write(&txp, txv.to_string()).unwrap();
    let mut child = start_apply(&root, &b, "2");
    let st = child.wait().unwrap();
    assert_eq!(st.code(), Some(1), "the new apply ran and timed out");
    assert_eq!(apply_state(&root, &id_d), "rolled-back");
}

/// r1 non-blocking: a rollback restores a symlink as a symlink (Debian's
/// /etc/resolv.conf -> systemd-resolved stub).
#[cfg(unix)]
#[test]
fn rollback_restores_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("etc")).unwrap();
    let a = tmp.path().join("a");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    let target = "../run/systemd/resolve/stub-resolv.conf";
    std::os::unix::fs::symlink(target, root.join("etc/resolv.conf")).unwrap();
    let st = start_apply(&root, &a, "2").wait().unwrap();
    assert_eq!(st.code(), Some(1), "unconfirmed: rolled back");
    let meta = std::fs::symlink_metadata(root.join("etc/resolv.conf")).unwrap();
    assert!(meta.file_type().is_symlink());
    assert_eq!(
        std::fs::read_link(root.join("etc/resolv.conf")).unwrap(),
        std::path::PathBuf::from(target)
    );
}

/// Production finding: an apply that changes only DNS data (a host override)
/// must reload unbound in place, keeping its cache, never restart it (port 53
/// would go away and the cache would be cold). Reservation-only changes reload
/// dnsmasq. Checked on the action plan of a scratch-root apply; the lab check
/// is a continuous `dig` loop during `apply` on the gateway VM.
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
        // Confirm once the transaction is installed.
        let cur = root.join("var/lib/panoptikon-gw/apply/current");
        let before = std::fs::read_to_string(&cur).unwrap_or_default();
        wait_for(
            || std::fs::read_to_string(&cur).unwrap_or_default() != before,
            "transaction",
        );
        let ok = gw()
            .args(["confirm", "--root"])
            .arg(&root)
            .output()
            .unwrap();
        assert!(ok.status.success());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let base = import_fixture();
    let first = apply(&render_to(&base, None, "a"));
    // First install: unbound's listening config appears, so it restarts.
    assert!(
        first.contains("would run: systemctl try-restart unbound.service"),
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
    assert!(!second.contains("try-restart unbound"), "{second}");
    assert!(!second.contains("dnsmasq"), "{second}");
    assert!(
        std::fs::read_to_string(root.join("etc/unbound/unbound.conf.d/panoptikon.conf"))
            .unwrap()
            .contains("newhost.home.example.test. A 10.99.0.77")
    );

    // Reservation-only change: dnsmasq reload (SIGHUP), unbound reload.
    let o: Overlay = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "dhcp": {"extra_reservations": [
            {"mac": "aa:bb:cc:00:03:01", "ip": "10.99.0.15", "hostname": "pinned"}
        ]}
    }))
    .unwrap();
    let third = apply(&render_to(&more, Some(&o), "c"));
    assert!(
        third.contains("would run: systemctl try-reload-or-restart dnsmasq.service"),
        "{third}"
    );
    assert!(!third.contains("try-restart dnsmasq"), "{third}");
    assert!(!third.contains("try-restart unbound"), "{third}");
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
// ------------------------------------------------------------------ review r2

/// The on-disk journal of the r1 apply (1fd0b13): `current`, `tx/<id>/tx.json`
/// without `services`/`symlink`, `decision` = confirm|rollback, a
/// `rolled-back` marker, `backup/`, and `installed.json` as a bare array.
fn write_r1_journal(root: &Path, id: &str, decision: Option<&str>) {
    let dir = root.join("var/lib/panoptikon-gw/apply");
    let tx = dir.join("tx").join(id);
    std::fs::create_dir_all(tx.join("backup/etc")).unwrap();
    std::fs::write(
        tx.join("tx.json"),
        format!(
            r#"{{
  "id": "{id}",
  "created": 1700000000,
  "deadline": 1700000300,
  "files": [
    {{ "path": "etc/legacy-removed.conf", "existed": true, "mode": 420 }},
    {{ "path": "etc/legacy-installed.conf", "existed": true, "mode": 420 }}
  ],
  "installed": ["etc/legacy-installed.conf"]
}}"#
        ),
    )
    .unwrap();
    std::fs::write(tx.join("backup/etc/legacy-removed.conf"), "OLD\n").unwrap();
    std::fs::write(tx.join("backup/etc/legacy-installed.conf"), "OLD\n").unwrap();
    if let Some(d) = decision {
        std::fs::write(tx.join("decision"), d).unwrap();
    }
    std::fs::write(dir.join("current"), id).unwrap();
    std::fs::write(
        dir.join("installed.json"),
        "[\n  \"etc/legacy-installed.conf\"\n]",
    )
    .unwrap();
    // What the confirmed r1 transaction left on disk.
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::write(root.join("etc/legacy-installed.conf"), "CONFIRMED\n").unwrap();
}

/// r2 B4: upgrading from r1 must never roll back an r1 transaction that was
/// confirmed. On 4b733d3 the missing `state` file read as `installing`, so the
/// next apply (deadline long past) restored the r1 backup.
#[test]
fn upgrade_from_r1_journal_keeps_the_confirmed_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let id = "1700000000-4242";
    write_r1_journal(&root, id, Some("confirm"));
    let a = tmp.path().join("a");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    let mut child = start_apply(&root, &a, "30");
    let cur = root.join("var/lib/panoptikon-gw/apply/current");
    wait_for(
        || {
            let c = std::fs::read_to_string(&cur).unwrap_or_default();
            c != id && apply_state(&root, &c) == "installed"
        },
        "new transaction installed",
    );
    let ok = gw()
        .args(["confirm", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(child.wait().unwrap().success());
    // Nothing of the r1 backup came back.
    assert!(
        !root.join("etc/legacy-removed.conf").exists(),
        "r1 backup restored"
    );
    assert_eq!(apply_state(&root, id), "confirmed");
    // The r1 inventory was honoured: its file is not part of the new tree.
    assert!(!root.join("etc/legacy-installed.conf").exists());

    // A legacy rolled-back transaction stays rolled back.
    let root2 = tmp.path().join("root2");
    write_r1_journal(&root2, id, Some("rollback"));
    std::fs::write(
        root2
            .join("var/lib/panoptikon-gw/apply/tx")
            .join(id)
            .join("rolled-back"),
        "1700000400\n",
    )
    .unwrap();
    assert_eq!(apply_state(&root2, id), "rolled-back");
    let st = gw()
        .args(["_recover", "--root"])
        .arg(&root2)
        .status()
        .unwrap();
    assert!(st.success());
    assert!(!root2.join("etc/legacy-removed.conf").exists());
    assert_eq!(
        tree_text(&root2, "etc/legacy-installed.conf"),
        "CONFIRMED\n"
    );
}

/// r2 B3: a confirm that arrives after the deadline (guard delayed) is
/// refused under the lock; the guard then rolls back.
#[test]
fn late_confirm_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let a = tmp.path().join("a");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    let mut child = start_apply(&root, &a, "2");
    let cur = root.join("var/lib/panoptikon-gw/apply/current");
    wait_for(
        || apply_state(&root, &std::fs::read_to_string(&cur).unwrap_or_default()) == "installed",
        "installed",
    );
    child.kill().unwrap(); // the in-process watcher is gone: the guard is "delayed"
    child.wait().unwrap();
    let id = std::fs::read_to_string(&cur).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2500));
    let late = gw()
        .args(["confirm", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        !late.status.success(),
        "a confirm after the deadline must fail"
    );
    assert!(String::from_utf8_lossy(&late.stderr).contains("past its deadline"));
    assert_eq!(apply_state(&root, &id), "installed");
    let st = gw()
        .args(["_post", "--root"])
        .arg(&root)
        .args(["--tx", id.trim()])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(apply_state(&root, &id), "rolled-back");
}

/// r2 B1: the confirmed inventory is the transaction's own record; a stale
/// installed.json (crash between the confirm and the cache write) does not
/// make the next apply keep files the confirmed tree no longer has.
#[test]
fn confirmed_inventory_survives_a_stale_installed_json() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    let mut no_ddns = import_fixture();
    no_ddns.ddns.clear();
    render::write_tree(&render::render(&no_ddns, None).unwrap(), &b).unwrap();
    let cur = root.join("var/lib/panoptikon-gw/apply/current");
    let run = |tree: &Path| {
        let before = std::fs::read_to_string(&cur).unwrap_or_default();
        let mut child = start_apply(&root, tree, "30");
        wait_for(
            || {
                let c = std::fs::read_to_string(&cur).unwrap_or_default();
                c != before && apply_state(&root, &c) == "installed"
            },
            "installed",
        );
        assert!(gw()
            .args(["confirm", "--root"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        assert!(child.wait().unwrap().success());
    };
    run(&a);
    assert!(root
        .join("usr/local/lib/panoptikon-gw/ddns-update")
        .exists());
    // Crash after `confirmed` was committed, before installed.json was written.
    std::fs::write(
        root.join("var/lib/panoptikon-gw/apply/installed.json"),
        "[]",
    )
    .unwrap();
    run(&b);
    assert!(
        !root
            .join("usr/local/lib/panoptikon-gw/ddns-update")
            .exists(),
        "a file of the confirmed tree that the new tree drops must be removed"
    );

    // r3 F2: same crash, then a candidate that rolls back in between.
    run(&a);
    std::fs::write(
        root.join("var/lib/panoptikon-gw/apply/installed.json"),
        "[]",
    )
    .unwrap();
    let _ = std::fs::remove_file(root.join("var/lib/panoptikon-gw/apply/committed"));
    let st = start_apply(&root, &b, "2").wait().unwrap();
    assert_eq!(st.code(), Some(1), "candidate rolled back");
    assert!(root
        .join("usr/local/lib/panoptikon-gw/ddns-update")
        .exists());
    run(&b);
    assert!(
        !root
            .join("usr/local/lib/panoptikon-gw/ddns-update")
            .exists(),
        "the last confirmed inventory must survive the rolled-back candidate"
    );
}

/// r2 non-blocking: a symlink target that is not UTF-8 is restored byte for byte.
#[cfg(unix)]
#[test]
fn rollback_restores_non_utf8_symlink_targets() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("etc")).unwrap();
    let a = tmp.path().join("a");
    render::write_tree(&render::render(&import_fixture(), None).unwrap(), &a).unwrap();
    let target = std::ffi::OsStr::from_bytes(b"../run/stub-\xff\xfe.conf");
    std::os::unix::fs::symlink(target, root.join("etc/resolv.conf")).unwrap();
    let st = start_apply(&root, &a, "2").wait().unwrap();
    assert_eq!(st.code(), Some(1));
    let got = std::fs::read_link(root.join("etc/resolv.conf")).unwrap();
    assert_eq!(got.as_os_str().as_bytes(), target.as_bytes());
}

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

/// r2 B6: reconcile waits at most 5 s for the lock and then fails without
/// touching the file, so unbound's ExecStartPre (which ignores the exit) and
/// apply (which propagates it) never hang.
#[test]
fn reconcile_lock_wait_is_bounded() {
    if !["sh", "awk", "flock", "mktemp"].iter().all(|t| have(t)) {
        eprintln!("SKIPPED reconcile_lock_wait_is_bounded: tools missing");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let names = dir.join("dhcp-dynamic.conf");
    let lockp = dir.join("lock");
    let body = "server:\n\tlocal-data: \"nas.home.example.test. A 10.99.0.123\"\n";
    std::fs::write(&names, body).unwrap();
    let script = content(&files, "usr/local/lib/panoptikon-gw/dhcp-event")
        .replace(
            "NAMES_FILE=\"/var/lib/unbound/panoptikon/dhcp-dynamic.conf\"",
            &format!("NAMES_FILE=\"{}\"", names.display()),
        )
        .replace(
            "LOCK=\"/run/panoptikon-gw-dhcp-names.lock\"",
            &format!("LOCK=\"{}\"", lockp.display()),
        );
    let script_path = dir.join("dhcp-event");
    std::fs::write(&script_path, script).unwrap();
    let path = stub_bin(dir, &[("logger", "#!/bin/sh\nexit 0\n".to_string())]);
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lockp)
        .unwrap();
    held.lock().unwrap();
    let t0 = std::time::Instant::now();
    let st = Command::new("sh")
        .arg(&script_path)
        .arg("reconcile")
        .env("PATH", &path)
        .status()
        .unwrap();
    let took = t0.elapsed();
    assert_eq!(st.code(), Some(75), "busy lock must fail reconcile");
    assert!(took < std::time::Duration::from_secs(10), "waited {took:?}");
    assert_eq!(std::fs::read_to_string(&names).unwrap(), body);
    drop(held);
    let st = Command::new("sh")
        .arg(&script_path)
        .arg("reconcile")
        .env("PATH", &path)
        .status()
        .unwrap();
    assert!(st.success());
    assert!(!std::fs::read_to_string(&names)
        .unwrap()
        .contains("nas.home"));
}

// ------------------------------------------------------------------ review r3

/// r3 F1: recovery never waits for the apply lock. On 13ba800 it blocked on
/// the lock held by apply while apply restarted a unit that requires it.
#[test]
fn recovery_does_not_wait_for_the_apply_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    write_r1_journal(&root, "1700000000-1", None); // an undecided transaction
    let held = panoptikon_gw::apply::lock(&root).unwrap();
    let mut child = gw()
        .args(["_recover", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_BOOT_ID", "a-later-boot")
        .spawn()
        .unwrap();
    let t0 = std::time::Instant::now();
    let st = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if t0.elapsed() > std::time::Duration::from_secs(5) {
            child.kill().ok();
            panic!("recovery waited for the apply lock");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(st.success());
    assert_eq!(
        apply_state(&root, "1700000000-1"),
        "installing",
        "untouched"
    );
    drop(held);
    // Free lock, a later boot: it recovers.
    let st = gw()
        .args(["_recover", "--root"])
        .arg(&root)
        .env("PANOPTIKON_GW_BOOT_ID", "a-later-boot")
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(apply_state(&root, "1700000000-1"), "rolled-back");
}

fn dhcp_event_in(dir: &Path, files: &[RenderedFile]) -> (PathBuf, PathBuf, PathBuf) {
    let names = dir.join("names/dhcp-dynamic.conf");
    let leases = dir.join("dnsmasq.leases");
    let script = content(files, "usr/local/lib/panoptikon-gw/dhcp-event")
        .replace(
            "NAMES_FILE=\"/var/lib/unbound/panoptikon/dhcp-dynamic.conf\"",
            &format!("NAMES_FILE=\"{}\"", names.display()),
        )
        .replace(
            "LOCK=\"/run/panoptikon-gw-dhcp-names.lock\"",
            &format!("LOCK=\"{}/lock\"", dir.display()),
        )
        .replace(
            "LEASES=\"/var/lib/misc/dnsmasq.leases\"",
            &format!("LEASES=\"{}\"", leases.display()),
        );
    let script_path = dir.join("dhcp-event");
    std::fs::write(&script_path, script).unwrap();
    (script_path, names, leases)
}

/// r3 F4: the runtime names are rebuilt from the live lease file: a lease
/// that expired during the pending window is gone, a new one is present,
/// configured names and addresses are never registered.
#[test]
fn dhcp_event_rebuild_follows_the_lease_file() {
    if !["sh", "awk", "flock", "mktemp", "cmp", "date"]
        .iter()
        .all(|t| have(t))
    {
        eprintln!("SKIPPED dhcp_event_rebuild: tools missing");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (script, names, leases) = dhcp_event_in(dir, &files);
    std::fs::create_dir_all(names.parent().unwrap()).unwrap();
    std::fs::write(
        &names,
        "server:\n\tlocal-data: \"oldie.home.example.test. A 10.99.0.140\"\n\tlocal-data-ptr: \"10.99.0.140 oldie.home.example.test.\"\n",
    )
    .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        &leases,
        format!(
            "{} aa:bb:cc:00:06:01 10.99.0.120 Laptop *\n{} aa:bb:cc:00:06:02 10.99.0.140 oldie *\n{} aa:bb:cc:00:06:03 10.99.0.141 nas *\n{} aa:bb:cc:00:06:04 10.99.0.12 thief *\n0 aa:bb:cc:00:06:05 10.99.0.142 forever *\n{} aa:bb:cc:00:06:06 10.98.0.5 outside *\n{} aa:bb:cc:00:06:07 10.99.0.143 web *\n",
            now + 3600,
            now - 10,
            now + 3600,
            now + 3600,
            now + 3600,
            now + 3600
        ),
    )
    .unwrap();
    let path = stub_bin(
        dir,
        &[
            ("logger", "#!/bin/sh\nexit 0\n".to_string()),
            ("unbound-control", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let st = Command::new("sh")
        .arg(&script)
        .arg("rebuild")
        .env("PATH", &path)
        .status()
        .unwrap();
    assert!(st.success());
    let t = std::fs::read_to_string(&names).unwrap();
    assert!(
        t.contains("local-data: \"laptop.home.example.test. A 10.99.0.120\""),
        "{t}"
    );
    assert!(
        t.contains("local-data-ptr: \"10.99.0.120 laptop.home.example.test.\""),
        "{t}"
    );
    assert!(
        t.contains("forever.home.example.test. A 10.99.0.142"),
        "{t}"
    );
    assert!(t.contains("web.home.example.test. A 10.99.0.143"), "{t}");
    for gone in ["oldie", "nas.home", "thief", "10.99.0.12\"", "10.98.0.5"] {
        assert!(!t.contains(gone), "{gone}:\n{t}");
    }
}

/// r3 F5: settle never blocks: with the DHCP lock busy it schedules a retry
/// (systemd-run) and succeeds; once it runs and changes the file it reloads
/// unbound, so a record written by an already running old hook is removed.
#[test]
fn dhcp_event_settle_retries_and_reloads() {
    if !["sh", "awk", "flock", "mktemp", "cmp", "date"]
        .iter()
        .all(|t| have(t))
    {
        eprintln!("SKIPPED dhcp_event_settle: tools missing");
        return;
    }
    let files = rendered();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (script, names, leases) = dhcp_event_in(dir, &files);
    std::fs::create_dir_all(names.parent().unwrap()).unwrap();
    std::fs::write(
        &names,
        "server:\n\tlocal-data: \"nas.home.example.test. A 10.99.0.150\"\n",
    )
    .unwrap();
    std::fs::write(&leases, "").unwrap();
    let calls = dir.join("calls.log");
    let rec = |tool: &str| format!("#!/bin/sh\necho \"{tool} $*\" >> {}\n", calls.display());
    let path = stub_bin(
        dir,
        &[
            ("unbound-control", rec("unbound-control")),
            ("systemd-run", rec("systemd-run")),
            ("logger", "#!/bin/sh\nexit 0\n".to_string()),
        ],
    );
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .unwrap();
    held.lock().unwrap();
    let st = Command::new("sh")
        .arg(&script)
        .arg("settle")
        .env("PATH", &path)
        .status()
        .unwrap();
    assert!(st.success(), "settle must not fail on a busy lock");
    let log = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        log.contains("systemd-run") && log.contains("settle"),
        "{log}"
    );
    assert!(
        std::fs::read_to_string(&names)
            .unwrap()
            .contains("nas.home"),
        "untouched while busy"
    );
    drop(held);
    let st = Command::new("sh")
        .arg(&script)
        .arg("settle")
        .env("PATH", &path)
        .status()
        .unwrap();
    assert!(st.success());
    assert!(!std::fs::read_to_string(&names)
        .unwrap()
        .contains("nas.home"));
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(log.contains("unbound-control -q reload"), "{log}");
}

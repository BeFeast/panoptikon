//! pfSense `config.xml` -> [`DesiredState`].
//!
//! The importer carries over exactly what is in use and refuses everything it
//! does not understand. Dead items that cannot affect traffic (a gateway on a
//! missing interface, an unreferenced PPP entry, a disabled rule) become
//! warnings. Secret values (PPPoE credentials, DDNS tokens) are only checked
//! for presence; the state stores Infisical references instead.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use base64::Engine;
use sha2::{Digest, Sha256};

use crate::api_check;
use crate::check::{self, normalize_mac, Issues};
use crate::custom_options;
use crate::model::*;
use crate::xml::{check_children, el, elements, els, has, node_text, opt_txt, txt, XNode, P};

/// Import options (none yet; Linux NIC names are render parameters).
#[derive(Debug, Default, Clone)]
pub struct ImportOptions {}

/// Free-text description: pfSense stores HTML entities (`&mdash;`, `&amp;`).
fn descr(n: XNode<'_>, name: &str) -> Option<String> {
    opt_txt(n, name).map(|t| decode_entities(&t))
}

/// Decode the HTML entities pfSense writes into descriptions.
pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find(';').filter(|e| *e <= 10);
        let decoded = end.and_then(|e| {
            let ent = &tail[1..e];
            let named = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                "mdash" | "ndash" | "minus" => Some('-'),
                "hellip" => Some('.'),
                _ => None,
            };
            named
                .or_else(|| {
                    let num = ent.strip_prefix('#')?;
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => num.parse().ok()?,
                    };
                    char::from_u32(code)
                })
                .map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &tail[e + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Ways an associated pfSense pass rule differs from the only shape the
/// rendered firewall reproduces: pass, interface wan, IPv4, source any (no
/// negation), destination exactly the target address and port (no
/// negation), no policy gateway. Protocol, address and port equality are
/// checked against the redirect separately.
fn associated_rule_differences(r: XNode<'_>) -> Vec<String> {
    let mut d = Vec::new();
    if !matches!(txt(r, "type").as_str(), "" | "pass") {
        d.push(format!("type {:?}", txt(r, "type")));
    }
    if txt(r, "interface") != "wan" {
        d.push(format!("interface {:?}", txt(r, "interface")));
    }
    if !matches!(txt(r, "ipprotocol").as_str(), "" | "inet") {
        d.push(format!("address family {:?}", txt(r, "ipprotocol")));
    }
    match el(r, "source") {
        Some(src) => {
            let kids: Vec<&str> = elements(src).map(|c| c.tag_name().name()).collect();
            if kids != ["any"] {
                d.push(format!("source <{}> instead of any", kids.join(">, <")));
            }
        }
        None => d.push("no source".into()),
    }
    match el(r, "destination") {
        Some(dst) => {
            let mut kids: Vec<&str> = elements(dst).map(|c| c.tag_name().name()).collect();
            kids.sort_unstable();
            if kids != ["address", "port"] {
                d.push(format!("destination <{}>", kids.join(">, <")));
            }
        }
        None => d.push("no destination".into()),
    }
    if opt_txt(r, "gateway").is_some() {
        d.push("policy gateway".into());
    }
    d
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// Import `config.xml`, optionally cross-checking REST API dumps in `api_dir`.
/// Returns the state plus warnings, or every problem found.
pub fn import_pfsense(
    xml: &[u8],
    api_dir: Option<&Path>,
    opts: &ImportOptions,
) -> Result<(DesiredState, Issues), Issues> {
    let mut issues = Issues::default();
    let text = match std::str::from_utf8(xml) {
        Ok(t) => t,
        Err(e) => {
            issues.error(format!("config.xml is not UTF-8: {e}"));
            return Err(issues);
        }
    };
    let doc = match roxmltree::Document::parse(text) {
        Ok(d) => d,
        Err(e) => {
            issues.error(format!("config.xml does not parse: {e}"));
            return Err(issues);
        }
    };
    let root = doc.root_element();
    if root.tag_name().name() != "pfsense" {
        issues.error(format!(
            "root element is <{}>, expected <pfsense>",
            root.tag_name().name()
        ));
        return Err(issues);
    }

    let mut imp = Importer {
        root,
        _opts: opts,
        issues: &mut issues,
    };
    let state = imp.run(sha256_hex(xml));
    let mut state = match state {
        Some(s) if !issues.has_errors() => s,
        _ => return Err(issues),
    };

    if let Some(dir) = api_dir {
        let (checked, api_issues) = api_check::cross_check(&state, dir);
        issues.extend(api_issues);
        state.source.api_cross_checked = checked;
    }

    let v = check::validate_state(&state);
    issues.extend(v);
    if issues.has_errors() {
        return Err(issues);
    }
    issues.warnings.sort();
    issues.warnings.dedup();
    state.source.warnings = issues.warnings.clone();
    Ok((state, issues))
}

struct Importer<'a, 'o> {
    root: XNode<'a>,
    _opts: &'o ImportOptions,
    issues: &'o mut Issues,
}

const TOP_LEVEL: &[(&str, P)] = &[
    ("version", P::One),
    ("lastchange", P::Ignore),
    ("revision", P::Ignore),
    ("theme", P::Ignore),
    ("system", P::One),
    ("interfaces", P::One),
    ("ppps", P::One),
    ("dhcpd", P::One),
    ("dhcpdv6", P::One),
    ("unbound", P::One),
    ("nat", P::One),
    ("filter", P::One),
    ("gateways", P::One),
    ("dyndnses", P::One),
    ("installedpackages", P::One),
    ("snmpd", P::One),
    ("dnsmasq", P::One),
    ("dhcrelay", P::One),
    ("dhcrelay6", P::One),
    ("ipsec", P::One),
    ("load_balancer", P::One),
    // Host administration, monitoring, UI: no effect on forwarding or services.
    ("sysctl", P::Ignore),
    ("rrd", P::Ignore),
    ("widgets", P::Ignore),
    ("cert", P::Ignore),
    ("ca", P::Ignore),
    ("crl", P::Ignore),
    ("syslog", P::Ignore),
    ("notifications", P::Ignore),
    ("diag", P::Ignore),
    ("cron", P::Ignore),
    ("ntpd", P::Ignore),
    ("hasync", P::Ignore),
    ("sshdata", P::Ignore),
    ("wol", P::Ignore),
    // Features that must be empty.
    ("vlans", P::Value),
    ("laggs", P::Value),
    ("gifs", P::Value),
    ("gres", P::Value),
    ("bridges", P::Value),
    ("qinqs", P::Value),
    ("wireless", P::Value),
    ("virtualip", P::Value),
    ("staticroutes", P::Value),
    ("aliases", P::Value),
    ("ifgroups", P::Value),
    ("schedules", P::Value),
    ("openvpn", P::Value),
    ("wireguard", P::Value),
    ("shaper", P::Value),
    ("dnshaper", P::Value),
    ("l7shaper", P::Value),
    ("captiveportal", P::Value),
    ("voucher", P::Value),
    ("pppoes", P::Value),
    ("ppps_server", P::Value),
    ("igmpproxy", P::Value),
    ("upnp", P::Value),
    ("switches", P::Value),
    ("proxyarp", P::Value),
    // pfSense 2.8 writes the DHCP backend at top level; only ISC is understood.
    ("dhcpbackend", P::Default(&["", "isc"])),
];

/// Packages that only add management APIs and do not change traffic.
const MANAGEMENT_PACKAGES: &[&str] = &["RESTAPI", "pfSense-pkg-RESTAPI"];

impl<'a> Importer<'a, '_> {
    fn err(&mut self, m: impl Into<String>) {
        self.issues.error(m);
    }
    fn warn(&mut self, m: impl Into<String>) {
        self.issues.warn(m);
    }

    fn section(&mut self, name: &str) -> Option<XNode<'a>> {
        el(self.root, name)
    }

    fn run(&mut self, config_sha256: String) -> Option<DesiredState> {
        check_children(self.root, "pfsense", TOP_LEVEL, true, self.issues);
        self.check_disabled_sections();

        let version = opt_txt(self.root, "version").unwrap_or_default();
        let system = self.system();
        let (wan, lan, ifaces) = self.interfaces()?;
        let firewall = self.filter();
        let dhcp = self.dhcp(&lan, &system);
        let dns = self.dns(&system);
        let nat = self.nat();
        let ddns = self.ddns();
        self.gateways_check(&ifaces);

        Some(DesiredState {
            schema_version: SCHEMA_VERSION,
            host: None,
            source: Source {
                kind: "pfsense-config-xml".into(),
                pfsense_config_version: version,
                config_sha256,
                api_cross_checked: Vec::new(),
                warnings: Vec::new(),
            },
            system,
            wan: Wan {
                monitor: self.monitor(),
                ..wan
            },
            lan,
            firewall,
            dhcp,
            dns,
            nat,
            ddns,
            management: None,
        })
    }

    /// Sections whose mere existence is fine but whose enabled content is not.
    fn check_disabled_sections(&mut self) {
        if let Some(s) = self.section("snmpd") {
            if has(s, "enable") {
                self.err("snmpd: SNMP daemon is enabled; not supported");
            }
        }
        if let Some(s) = self.section("dnsmasq") {
            if has(s, "enable") {
                self.err("dnsmasq: DNS forwarder is enabled; only the DNS resolver (unbound) is supported");
            }
        }
        for name in ["dhcrelay", "dhcrelay6"] {
            if let Some(s) = self.section(name) {
                if has(s, "enable") {
                    self.err(format!("{name}: DHCP relay is enabled; not supported"));
                }
            }
        }
        if let Some(s) = self.section("ipsec") {
            for c in elements(s) {
                let n = c.tag_name().name();
                match n {
                    // Global knobs that exist on every install.
                    "vtimaps" | "logging" | "async_crypto" | "uniqueids" => {}
                    "client" if crate::xml::is_blank(c) => {}
                    _ if crate::xml::is_blank(c) => {}
                    _ => self.err(format!("ipsec/{n}: IPsec is configured; not supported")),
                }
            }
        }
        if let Some(s) = self.section("load_balancer") {
            for c in elements(s) {
                let n = c.tag_name().name();
                if n != "monitor_type" {
                    self.err(format!(
                        "load_balancer/{n}: load balancer is configured; not supported"
                    ));
                }
            }
        }
        if let Some(s) = self.section("dhcpdv6") {
            for c in elements(s) {
                if has(c, "enable") {
                    self.err(format!(
                        "dhcpdv6/{}: DHCPv6 server is enabled; IPv6 is not supported",
                        c.tag_name().name()
                    ));
                }
            }
        }
        if let Some(s) = self.section("installedpackages") {
            for p in els(s, "package") {
                let name = txt(p, "name");
                if !MANAGEMENT_PACKAGES.contains(&name.as_str()) {
                    self.err(format!(
                        "installedpackages: package {name:?} is installed; only management packages ({}) are understood",
                        MANAGEMENT_PACKAGES.join(", ")
                    ));
                }
            }
        }
    }

    fn system(&mut self) -> System {
        let Some(s) = self.section("system") else {
            self.err("system: section missing");
            return System {
                hostname: String::new(),
                domain: String::new(),
            };
        };
        // `system` is mostly host administration (users, web GUI, time zone).
        // Only the keys below change traffic or services; the rest is ignored.
        check_children(
            s,
            "system",
            &[
                ("hostname", P::One),
                ("domain", P::One),
                ("dnsserver", P::Many),
                ("ipv6allow", P::Flag),
                ("disablefilter", P::Flag),
                ("disablenatreflection", P::One),
                ("enablenatreflectionpurenat", P::Flag),
                ("enablenatreflectionhelper", P::Flag),
                ("enablebinatreflection", P::Flag),
                ("dnsallowoverride", P::One),
                ("dns1gw", P::Default(&["", "none"])),
                ("dns2gw", P::Default(&["", "none"])),
                ("dns3gw", P::Default(&["", "none"])),
                ("dns4gw", P::Default(&["", "none"])),
            ],
            false,
            self.issues,
        );
        if has(s, "dnsallowoverride") {
            self.warn("system/dnsallowoverride: DNS servers learned from the ISP are not used; only system/dnsserver upstreams are rendered");
        }
        System {
            hostname: txt(s, "hostname").to_ascii_lowercase(),
            domain: txt(s, "domain").to_ascii_lowercase(),
        }
    }

    fn interfaces(&mut self) -> Option<(Wan, Lan, BTreeMap<String, bool>)> {
        let Some(ifs) = self.section("interfaces") else {
            self.err("interfaces: section missing");
            return None;
        };
        // interface key -> enabled
        let mut ifaces = BTreeMap::new();
        for c in elements(ifs) {
            let key = c.tag_name().name().to_string();
            let enabled = has(c, "enable");
            ifaces.insert(key.clone(), enabled);
            if key != "wan" && key != "lan" {
                let descr = txt(c, "descr");
                if enabled {
                    self.err(format!(
                        "interfaces/{key} ({descr}): extra interface is enabled; only WAN and LAN are supported"
                    ));
                } else {
                    self.warn(format!(
                        "interfaces/{key} ({descr}): disabled interface ignored"
                    ));
                }
            }
        }
        let (Some(w), Some(l)) = (el(ifs, "wan"), el(ifs, "lan")) else {
            self.err("interfaces: both <wan> and <lan> are required");
            return None;
        };
        let wan = self.wan(w);
        let lan = self.lan(l);
        Some((wan, lan, ifaces))
    }

    fn wan(&mut self, w: XNode<'a>) -> Wan {
        check_children(
            w,
            "interfaces/wan",
            &[
                ("enable", P::One),
                ("if", P::One),
                ("ipaddr", P::One),
                ("descr", P::Ignore),
                ("mtu", P::Default(&["", "1492"])),
                ("mss", P::One),
                ("blockpriv", P::One),
                ("blockbogons", P::One),
                ("spoofmac", P::Value),
                ("media", P::Value),
                ("mediaopt", P::Value),
                ("ipaddrv6", P::Default(&["", "none"])),
                ("subnet", P::Value),
                ("gateway", P::Value),
                ("subnetv6", P::Value),
                ("gatewayv6", P::Value),
                ("dhcphostname", P::Value),
                ("dhcprejectfrom", P::Value),
                ("alias-address", P::Value),
                ("alias-subnet", P::Value),
                ("dhcp6-duid", P::Value),
                ("dhcp6-ia-pd-len", P::Default(&["", "0"])),
                ("dhcp6prefixonly", P::Flag),
                ("dhcp6usev4iface", P::Flag),
                ("track6-interface", P::Value),
                ("track6-prefix-id", P::Default(&["", "0"])),
                ("prefix-6rd", P::Value),
                ("gateway-6rd", P::Value),
                ("adv_dhcp_pt_timeout", P::Value),
                ("adv_dhcp_pt_retry", P::Value),
                ("adv_dhcp_pt_select_timeout", P::Value),
                ("adv_dhcp_pt_reboot", P::Value),
                ("adv_dhcp_pt_backoff_cutoff", P::Value),
                ("adv_dhcp_pt_initial_interval", P::Value),
                ("adv_dhcp_pt_values", P::Default(&["", "SavedCfg"])),
                ("adv_dhcp_send_options", P::Value),
                ("adv_dhcp_request_options", P::Value),
                ("adv_dhcp_required_options", P::Value),
                ("adv_dhcp_option_modifiers", P::Value),
                ("adv_dhcp_config_advanced", P::Value),
                ("adv_dhcp_config_file_override", P::Value),
                ("adv_dhcp_config_file_override_path", P::Value),
            ],
            true,
            self.issues,
        );
        if !has(w, "enable") {
            self.err("interfaces/wan: WAN is disabled");
        }
        if txt(w, "ipaddr") != "pppoe" {
            self.err(format!(
                "interfaces/wan/ipaddr {:?}: only PPPoE WAN is supported",
                txt(w, "ipaddr")
            ));
        }
        let ppp_if = txt(w, "if");
        let mss = txt(w, "mss");
        if !mss.is_empty() {
            self.warn(format!(
                "interfaces/wan/mss {mss}: replaced by MSS clamping to the route MTU"
            ));
        }

        // Find the PPP entry this WAN uses; others are dead.
        let mut nic = String::new();
        let mut service_name = None;
        if let Some(ppps) = self.section("ppps") {
            check_children(ppps, "ppps", &[("ppp", P::Many)], true, self.issues);
            for p in els(ppps, "ppp") {
                let pif = txt(p, "if");
                if pif != ppp_if {
                    let ptype = txt(p, "type");
                    self.warn(format!(
                        "ppps/ppp {pif:?} ({ptype}): not referenced by any interface; ignored"
                    ));
                    continue;
                }
                if !nic.is_empty() {
                    self.err(format!("ppps: more than one entry for {ppp_if:?}"));
                }
                let (n, s) = self.ppp(p);
                nic = n;
                service_name = s;
            }
        }
        if nic.is_empty() {
            self.err(format!(
                "interfaces/wan/if {ppp_if:?}: no matching ppps/ppp entry"
            ));
        }
        Wan {
            pfsense_nic: nic,
            ppp_ifname: PPP_IFNAME.into(),
            pppoe: Pppoe {
                username_ref: PPPOE_USER_REF.into(),
                password_ref: PPPOE_PASSWORD_REF.into(),
                service_name,
            },
            mtu: PPPOE_MTU,
            mss_clamp: true,
            block_private: has(w, "blockpriv"),
            block_bogons: has(w, "blockbogons"),
            monitor: Monitor {
                ip: None,
                disabled: false,
            },
        }
    }

    /// Returns (pfSense NIC, service name). Never reads secret values beyond presence.
    fn ppp(&mut self, p: XNode<'a>) -> (String, Option<String>) {
        check_children(
            p,
            "ppps/ppp",
            &[
                ("ptpid", P::Ignore),
                ("type", P::One),
                ("if", P::One),
                ("ports", P::One),
                ("username", P::One),
                ("password", P::One),
                ("provider", P::One),
                ("descr", P::Ignore),
                ("uptime", P::Ignore),
                ("hostuniq", P::Value),
                ("ondemand", P::Flag),
                ("idletimeout", P::Default(&["", "0"])),
                ("mtu", P::Default(&["", "1492"])),
                ("mru", P::Default(&["", "1492"])),
                ("mrru", P::Value),
                ("bandwidth", P::Value),
                ("shortseq", P::Flag),
                ("acfcomp", P::Flag),
                ("protocomp", P::Flag),
                ("vjcomp", P::Flag),
                // mpd's own MSS fix; replaced by nftables clamping.
                ("tcpmssfix", P::Ignore),
                ("pppoe-reset-type", P::Value),
                ("pppoe_resetdate", P::Value),
                ("pppoe_resethour", P::Value),
                ("pppoe_resetminute", P::Value),
                ("pppoe_pr_custom", P::Flag),
                ("pppoe_pr_preset_val", P::Value),
                ("pppoe-multilink-over-singlelink", P::Flag),
                ("localip", P::Value),
                ("subnet", P::Value),
                ("gateway", P::Value),
                ("phone", P::Value),
                ("apn", P::Value),
                ("apnum", P::Value),
                ("connect-timeout", P::Value),
            ],
            true,
            self.issues,
        );
        if txt(p, "type") != "pppoe" {
            self.err(format!(
                "ppps/ppp type {:?}: only pppoe is supported",
                txt(p, "type")
            ));
        }
        let ports = txt(p, "ports");
        if !ports.contains(',') && !ports.is_empty() && !crate::check::is_nic_name(&ports) {
            self.err(format!(
                "ppps/ppp ports {:?}: not an interface identifier",
                ports.escape_debug().to_string()
            ));
        }
        if ports.contains(',') {
            self.err(format!(
                "ppps/ppp ports {ports:?}: multilink PPP is not supported"
            ));
        }
        if ports.contains('.') || self.is_vlan_if(&ports) {
            self.err(format!(
                "ppps/ppp ports {ports:?}: PPPoE over a VLAN is not supported (WAN must be untagged)"
            ));
        }
        if ports.is_empty() {
            self.err("ppps/ppp: no NIC in <ports>");
        }
        if txt(p, "username").is_empty() {
            self.err("ppps/ppp: PPPoE username is empty");
        }
        if txt(p, "password").is_empty() {
            self.err("ppps/ppp: PPPoE password is empty");
        }
        (ports, opt_txt(p, "provider"))
    }

    fn is_vlan_if(&mut self, name: &str) -> bool {
        self.section("vlans")
            .map(|v| els(v, "vlan").any(|x| txt(x, "vlanif") == name))
            .unwrap_or(false)
    }

    fn lan(&mut self, l: XNode<'a>) -> Lan {
        check_children(
            l,
            "interfaces/lan",
            &[
                ("enable", P::One),
                ("if", P::One),
                ("ipaddr", P::One),
                ("subnet", P::One),
                ("descr", P::Ignore),
                ("spoofmac", P::Value),
                ("media", P::Value),
                ("mediaopt", P::Value),
                ("mtu", P::Value),
                ("mss", P::Value),
                ("blockpriv", P::Flag),
                ("blockbogons", P::Flag),
                ("gateway", P::Value),
                ("ipaddrv6", P::Default(&["", "none"])),
                ("subnetv6", P::Value),
                ("gatewayv6", P::Value),
                ("track6-interface", P::Value),
                ("track6-prefix-id", P::Default(&["", "0"])),
            ],
            true,
            self.issues,
        );
        if !has(l, "enable") {
            self.err("interfaces/lan: LAN is disabled");
        }
        let pf_nic = txt(l, "if");
        if !pf_nic.is_empty() && !crate::check::is_nic_name(&pf_nic) {
            self.err(format!(
                "interfaces/lan/if {:?}: not an interface identifier",
                pf_nic.escape_debug().to_string()
            ));
        }
        if pf_nic.contains('.') || self.is_vlan_if(&pf_nic) {
            self.err(format!(
                "interfaces/lan/if {pf_nic:?}: LAN on a VLAN is not supported"
            ));
        }
        let address = match txt(l, "ipaddr").parse::<Ipv4Addr>() {
            Ok(a) => a,
            Err(_) => {
                self.err(format!(
                    "interfaces/lan/ipaddr {:?}: only a static IPv4 address is supported",
                    txt(l, "ipaddr")
                ));
                Ipv4Addr::UNSPECIFIED
            }
        };
        let prefix = match txt(l, "subnet").parse::<u8>() {
            Ok(p) if p <= 32 => p,
            _ => {
                self.err(format!(
                    "interfaces/lan/subnet {:?}: not a prefix length",
                    txt(l, "subnet")
                ));
                24
            }
        };
        if pf_nic.is_empty() {
            self.err("interfaces/lan/if is empty");
        }
        Lan {
            pfsense_nic: pf_nic,
            address,
            prefix,
        }
    }

    fn gateways_check(&mut self, ifaces: &BTreeMap<String, bool>) {
        let Some(g) = self.section("gateways") else {
            return;
        };
        check_children(
            g,
            "gateways",
            &[
                ("gateway_item", P::Many),
                ("gateway_group", P::Value),
                ("defaultgw4", P::One),
                ("defaultgw6", P::One),
            ],
            true,
            self.issues,
        );
        let mut wan_gw = None;
        let mut dead = BTreeSet::new();
        for item in els(g, "gateway_item") {
            let name = txt(item, "name");
            let iface = txt(item, "interface");
            match ifaces.get(&iface) {
                None => {
                    self.warn(format!(
                        "gateways/gateway_item {name:?}: interface {iface:?} does not exist; ignored"
                    ));
                    dead.insert(name);
                    continue;
                }
                Some(false) => {
                    self.warn(format!(
                        "gateways/gateway_item {name:?}: interface {iface:?} is disabled; ignored"
                    ));
                    dead.insert(name);
                    continue;
                }
                Some(true) => {}
            }
            self.gateway_item_check(item, &name);
            let proto = txt(item, "ipprotocol");
            if iface == "wan" && proto == "inet6" {
                self.warn(format!(
                    "gateways/gateway_item {name:?}: IPv6 gateway ignored (IPv6 is not enabled)"
                ));
                dead.insert(name);
                continue;
            }
            if iface != "wan" {
                self.err(format!(
                    "gateways/gateway_item {name:?} on {iface:?}: only the WAN gateway is supported"
                ));
                continue;
            }
            if !proto.is_empty() && proto != "inet" {
                self.err(format!(
                    "gateways/gateway_item {name:?}: ipprotocol {proto:?} not understood"
                ));
            }
            // pfSense writes an empty <gateway> for a PPPoE (dynamic) gateway.
            if !matches!(txt(item, "gateway").as_str(), "" | "dynamic") {
                self.err(format!(
                    "gateways/gateway_item {name:?}: WAN gateway must be dynamic (PPPoE peer)"
                ));
            }
            if wan_gw.replace(name.clone()).is_some() {
                self.err("gateways: more than one IPv4 gateway on WAN");
            }
        }
        let def = txt(g, "defaultgw4");
        if def == "-" {
            self.err("gateways/defaultgw4 is \"-\" (no default route); not supported");
        } else if !def.is_empty() && Some(&def) != wan_gw.as_ref() {
            self.err(format!(
                "gateways/defaultgw4 {def:?}: default gateway must be the WAN gateway"
            ));
        }
        let def6 = txt(g, "defaultgw6");
        if !def6.is_empty() && def6 != "-" && !dead.contains(&def6) {
            self.err(format!(
                "gateways/defaultgw6 {def6:?}: IPv6 default gateway set; IPv6 is not supported"
            ));
        }
    }

    fn gateway_item_check(&mut self, item: XNode<'a>, name: &str) {
        check_children(
            item,
            &format!("gateways/gateway_item[{name}]"),
            &[
                ("interface", P::One),
                ("gateway", P::One),
                ("name", P::One),
                ("ipprotocol", P::One),
                ("descr", P::Ignore),
                ("monitor", P::One),
                ("monitor_disable", P::One),
                ("action_disable", P::Ignore),
                ("weight", P::Default(&["", "1"])),
                ("force_down", P::Flag),
                ("nonlocalgateway", P::Flag),
                ("dpinger_dont_add_static_route", P::Ignore),
                ("gw_down_kill_states", P::Ignore),
                ("friendlyiface", P::Ignore),
                ("defaultgw", P::Ignore),
                ("interval", P::Default(&[""])),
                ("loss_interval", P::Default(&[""])),
                ("time_period", P::Default(&[""])),
                ("alert_interval", P::Default(&[""])),
                ("latencylow", P::Default(&[""])),
                ("latencyhigh", P::Default(&[""])),
                ("losslow", P::Default(&[""])),
                ("losshigh", P::Default(&[""])),
                ("data_payload", P::Default(&[""])),
            ],
            true,
            self.issues,
        );
    }

    fn monitor(&mut self) -> Monitor {
        let mut m = Monitor {
            ip: None,
            disabled: false,
        };
        let Some(g) = self.section("gateways") else {
            return m;
        };
        for item in els(g, "gateway_item") {
            if txt(item, "interface") != "wan" || txt(item, "ipprotocol") == "inet6" {
                continue;
            }
            m.disabled = has(item, "monitor_disable");
            let mon = txt(item, "monitor");
            if !mon.is_empty() && mon != "dynamic" {
                match mon.parse::<Ipv4Addr>() {
                    Ok(ip) => m.ip = Some(ip),
                    Err(_) => self.err(format!(
                        "gateways/gateway_item monitor {mon:?}: not an IPv4 address"
                    )),
                }
            }
        }
        m
    }

    /// Name of the IPv4 gateway on WAN, if configured.
    fn wan_gateway_name(&mut self) -> Option<String> {
        let g = self.section("gateways")?;
        els(g, "gateway_item")
            .find(|i| txt(*i, "interface") == "wan" && txt(*i, "ipprotocol") != "inet6")
            .map(|i| txt(i, "name"))
    }

    fn filter(&mut self) -> Firewall {
        let mut fw = Firewall {
            lan_to_wan_allowed: false,
            log_drops: true,
        };
        let nat_ids: BTreeSet<String> = self
            .section("nat")
            .map(|n| {
                els(n, "rule")
                    .filter_map(|r| opt_txt(r, "associated-rule-id"))
                    .collect()
            })
            .unwrap_or_default();
        let wan_gw = self.wan_gateway_name();
        let Some(f) = self.section("filter") else {
            return fw;
        };
        check_children(
            f,
            "filter",
            &[
                ("rule", P::Many),
                ("separator", P::Ignore),
                ("bypassstaticroutes", P::Flag),
            ],
            true,
            self.issues,
        );
        for (idx, r) in els(f, "rule").enumerate() {
            let descr = txt(r, "descr");
            let who = format!("filter/rule[{idx}] ({descr})");
            check_children(
                r,
                &who,
                &[
                    ("id", P::Ignore),
                    ("tracker", P::Ignore),
                    ("type", P::One),
                    ("interface", P::One),
                    ("ipprotocol", P::One),
                    ("protocol", P::One),
                    ("source", P::One),
                    ("destination", P::One),
                    ("descr", P::Ignore),
                    ("created", P::Ignore),
                    ("updated", P::Ignore),
                    ("associated-rule-id", P::One),
                    ("disabled", P::One),
                    ("log", P::Ignore),
                    ("tag", P::Default(&[""])),
                    ("tagged", P::Default(&[""])),
                    ("max", P::Default(&[""])),
                    ("max-src-nodes", P::Default(&[""])),
                    ("max-src-conn", P::Default(&[""])),
                    ("max-src-states", P::Default(&[""])),
                    ("max-src-conn-rate", P::Default(&[""])),
                    ("max-src-conn-rates", P::Default(&[""])),
                    ("statetimeout", P::Default(&[""])),
                    ("statepolicy", P::Default(&[""])),
                    ("statetype", P::Default(&["", "keep state"])),
                    ("os", P::Default(&[""])),
                    ("floating", P::Flag),
                    ("quick", P::Flag),
                    ("direction", P::Value),
                    ("gateway", P::One),
                    ("sched", P::Value),
                    ("dnpipe", P::Value),
                    ("pdnpipe", P::Value),
                    ("ackqueue", P::Value),
                    ("defaultqueue", P::Value),
                    ("icmptype", P::Value),
                    ("icmp6-type", P::Value),
                    ("allowopts", P::Flag),
                    ("disablereplyto", P::Flag),
                    ("nosync", P::Ignore),
                    ("nopfsync", P::Flag),
                    ("tcpflags1", P::Value),
                    ("tcpflags2", P::Value),
                    ("tcpflags_any", P::Flag),
                    ("vlanprio", P::Value),
                    ("vlanprioset", P::Value),
                ],
                true,
                self.issues,
            );
            let disabled = has(r, "disabled");
            // A policy-route gateway is only harmless when it is the WAN
            // gateway, i.e. the default route anyway.
            if let Some(gw) = opt_txt(r, "gateway") {
                if Some(&gw) == wan_gw.as_ref() {
                    self.warn(format!(
                        "{who}: policy route via the WAN gateway {gw} is the default route; imported without it"
                    ));
                } else {
                    self.err(format!(
                        "{who}: policy routing via gateway {gw:?} is not supported (only the WAN gateway)"
                    ));
                }
            }
            if let Some(assoc) = opt_txt(r, "associated-rule-id") {
                if !nat_ids.contains(&assoc) {
                    self.err(format!(
                        "{who}: associated-rule-id {assoc:?} matches no port forward"
                    ));
                } else if !matches!(txt(r, "type").as_str(), "" | "pass")
                    || txt(r, "interface") != "wan"
                {
                    // pfSense writes associated NAT rules without <type> (= pass).
                    self.err(format!(
                        "{who}: port-forward rule must be a pass rule on WAN"
                    ));
                }
                continue;
            }
            let is_lan_allow = txt(r, "type") == "pass"
                && txt(r, "interface") == "lan"
                && txt(r, "protocol").is_empty()
                && el(r, "source")
                    .is_some_and(|s| elements(s).count() == 1 && txt(s, "network") == "lan")
                && el(r, "destination").is_some_and(|d| elements(d).count() == 1 && has(d, "any"));
            if !is_lan_allow {
                if disabled {
                    self.warn(format!("{who}: disabled rule ignored"));
                } else {
                    self.err(format!(
                        "{who}: only the default LAN allow rules and port-forward rules are supported"
                    ));
                }
                continue;
            }
            match (txt(r, "ipprotocol").as_str(), disabled) {
                (_, true) => self.warn(format!("{who}: disabled LAN allow rule ignored")),
                ("inet", false) => fw.lan_to_wan_allowed = true,
                ("inet6", false) => self.warn(format!(
                    "{who}: IPv6 LAN allow rule ignored (IPv6 is not enabled)"
                )),
                ("inet46", false) => {
                    self.warn(format!(
                        "{who}: IPv4+IPv6 LAN allow rule imported as IPv4 only"
                    ));
                    fw.lan_to_wan_allowed = true;
                }
                (p, false) => self.err(format!("{who}: ipprotocol {p:?} not understood")),
            }
        }
        fw
    }

    fn dhcp(&mut self, lan: &Lan, system: &System) -> Option<Dhcp> {
        let d = self.section("dhcpd")?;
        for c in elements(d) {
            let n = c.tag_name().name();
            if n != "lan" {
                if has(c, "enable") {
                    self.err(format!(
                        "dhcpd/{n}: DHCP server enabled on an interface other than LAN"
                    ));
                } else {
                    self.warn(format!("dhcpd/{n}: disabled DHCP scope ignored"));
                }
            }
        }
        let l = el(d, "lan")?;
        check_children(
            l,
            "dhcpd/lan",
            &[
                ("enable", P::One),
                ("range", P::One),
                ("netmask", P::Default(&[""])),
                ("defaultleasetime", P::One),
                ("maxleasetime", P::One),
                ("dnsserver", P::Many),
                ("domain", P::One),
                ("gateway", P::One),
                ("staticmap", P::Many),
                ("disablepingcheck", P::One),
                ("dhcpleaseinlocaltime", P::Ignore),
                ("statsgraph", P::Ignore),
                ("failover_peerip", P::Value),
                ("ddnsdomain", P::Value),
                ("ddnsdomainprimary", P::Value),
                ("ddnsdomainprimaryport", P::Value),
                ("ddnsdomainsecondaryport", P::Value),
                ("dnsregpolicy", P::Default(&["", "default"])),
                ("ddnsdomainsecondary", P::Value),
                ("ddnsdomainkeyname", P::Value),
                ("ddnsdomainkeyalgorithm", P::Default(&["", "hmac-md5"])),
                ("ddnsdomainkey", P::Secret),
                ("ddnsupdate", P::Flag),
                ("ddnsforcehostname", P::Flag),
                ("ddnsreverse", P::Flag),
                ("ddnsclientupdates", P::Default(&["", "allow"])),
                ("mac_allow", P::Value),
                ("mac_deny", P::Value),
                ("ntpserver", P::Value),
                ("winsserver", P::Value),
                ("tftp", P::Value),
                ("ldap", P::Value),
                ("netboot", P::Flag),
                ("nextserver", P::Value),
                ("filename", P::Value),
                ("filename32", P::Value),
                ("filename64", P::Value),
                ("filename32arm", P::Value),
                ("filename64arm", P::Value),
                ("uefihttpboot", P::Value),
                ("rootpath", P::Value),
                ("domainsearchlist", P::Value),
                ("denyunknown", P::Flag),
                ("ignoreclientuids", P::Flag),
                ("ignorebootp", P::Flag),
                ("staticarp", P::Flag),
                ("nonak", P::Flag),
                ("numberoptions", P::Value),
                ("pool", P::Value),
                ("earlydnsregpolicy", P::Default(&["", "default"])),
                ("custom_kea_config", P::Value),
            ],
            true,
            self.issues,
        );
        if !has(l, "enable") {
            self.warn("dhcpd/lan: DHCP server is disabled; no DHCP config rendered");
            return None;
        }
        if has(l, "disablepingcheck") {
            self.warn("dhcpd/lan/disablepingcheck: dnsmasq keeps its ping check before offering an address");
        }
        let ip = |s: &mut Self, v: String, what: &str| -> Ipv4Addr {
            v.parse().unwrap_or_else(|_| {
                s.err(format!("dhcpd/lan/{what} {v:?}: not an IPv4 address"));
                Ipv4Addr::UNSPECIFIED
            })
        };
        let range = el(l, "range");
        let range_start = ip(
            self,
            range.map(|r| txt(r, "from")).unwrap_or_default(),
            "range/from",
        );
        let range_end = ip(
            self,
            range.map(|r| txt(r, "to")).unwrap_or_default(),
            "range/to",
        );
        let default_lease_secs = self
            .secs(l, "dhcpd/lan", "defaultleasetime")
            .unwrap_or(7200);
        let max_lease_secs = self.secs(l, "dhcpd/lan", "maxleasetime");
        let gateway = match opt_txt(l, "gateway") {
            None => lan.address,
            Some(g) if g == "none" => {
                self.err("dhcpd/lan/gateway \"none\": clients without a router are not supported");
                lan.address
            }
            Some(g) => ip(self, g, "gateway"),
        };
        let mut dns_servers: Vec<Ipv4Addr> = els(l, "dnsserver")
            .map(node_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .into_iter()
            .map(|s| ip(self, s, "dnsserver"))
            .collect();
        if dns_servers.is_empty() {
            // pfSense hands out its own LAN address when the resolver is enabled.
            dns_servers.push(lan.address);
        }
        let domain = opt_txt(l, "domain")
            .map(|d| d.to_ascii_lowercase())
            .unwrap_or_else(|| system.domain.clone());

        let mut reservations = Vec::new();
        for (idx, m) in els(l, "staticmap").enumerate() {
            if let Some(r) = self.staticmap(m, idx) {
                reservations.push(r);
            }
        }
        reservations.sort_by_key(|r| u32::from(r.ip));
        Some(Dhcp {
            range_start,
            range_end,
            default_lease_secs,
            max_lease_secs,
            gateway,
            dns_servers,
            domain,
            reservations,
        })
    }

    fn secs(&mut self, n: XNode<'a>, path: &str, name: &str) -> Option<u32> {
        let v = opt_txt(n, name)?;
        match v.parse::<u32>() {
            Ok(s) => Some(s),
            Err(_) => {
                self.err(format!("{path}/{name} {v:?}: not a number of seconds"));
                None
            }
        }
    }

    fn staticmap(&mut self, m: XNode<'a>, idx: usize) -> Option<Reservation> {
        let raw_mac = txt(m, "mac");
        let who = format!("dhcpd/lan/staticmap[{idx}] ({raw_mac})");
        check_children(
            m,
            &who,
            &[
                ("mac", P::One),
                ("cid", P::One),
                ("ipaddr", P::One),
                ("hostname", P::One),
                ("descr", P::One),
                ("defaultleasetime", P::One),
                ("maxleasetime", P::One),
                ("gateway", P::Default(&[""])),
                ("domain", P::Default(&[""])),
                ("domainsearchlist", P::Default(&[""])),
                ("ddnsdomain", P::Value),
                ("ddnsdomainprimary", P::Value),
                ("ddnsdomainprimaryport", P::Value),
                ("ddnsdomainsecondaryport", P::Value),
                ("dnsregpolicy", P::Default(&["", "default"])),
                ("ddnsdomainsecondary", P::Value),
                ("ddnsdomainkeyname", P::Value),
                ("ddnsdomainkeyalgorithm", P::Default(&["", "hmac-md5"])),
                ("ddnsdomainkey", P::Secret),
                ("dnsserver", P::Value),
                ("ntpserver", P::Value),
                ("winsserver", P::Value),
                ("tftp", P::Value),
                ("ldap", P::Value),
                ("nextserver", P::Value),
                ("filename", P::Value),
                ("filename32", P::Value),
                ("filename64", P::Value),
                ("filename32arm", P::Value),
                ("filename64arm", P::Value),
                ("uefihttpboot", P::Value),
                ("rootpath", P::Value),
                ("numberoptions", P::Value),
                ("arp_table_static_entry", P::Flag),
                ("earlydnsregpolicy", P::Default(&["", "default"])),
                ("custom_kea_config", P::Value),
            ],
            true,
            self.issues,
        );
        if opt_txt(m, "cid").is_some() {
            self.warn(format!(
                "{who}: DHCP client identifier ignored; dnsmasq matches this reservation by MAC"
            ));
        }
        let Some(mac) = normalize_mac(&raw_mac) else {
            self.err(format!("{who}: MAC {raw_mac:?} is not valid"));
            return None;
        };
        let ip = match txt(m, "ipaddr").parse::<Ipv4Addr>() {
            Ok(ip) => ip,
            Err(_) => {
                self.err(format!(
                    "{who}: IP {:?} is missing or invalid (MAC-only reservations are not supported)",
                    txt(m, "ipaddr")
                ));
                return None;
            }
        };
        Some(Reservation {
            mac,
            ip,
            hostname: opt_txt(m, "hostname").map(|h| h.to_ascii_lowercase()),
            description: descr(m, "descr"),
            default_lease_secs: self.secs(m, &who, "defaultleasetime"),
            max_lease_secs: self.secs(m, &who, "maxleasetime"),
            from_overlay: false,
        })
    }

    fn dns(&mut self, system: &System) -> Dns {
        let mut upstream = Vec::new();
        if let Some(s) = self.section("system") {
            for d in els(s, "dnsserver").map(node_text).filter(|t| !t.is_empty()) {
                match d.parse::<IpAddr>() {
                    Ok(IpAddr::V4(v4)) => upstream.push(v4),
                    Ok(IpAddr::V6(_)) => self.err(format!(
                        "system/dnsserver {d}: IPv6 upstream; IPv6 is not supported"
                    )),
                    Err(_) => self.err(format!("system/dnsserver {d:?}: not an IP address")),
                }
            }
        }
        let empty = Dns {
            dnssec: false,
            hide_identity: false,
            hide_version: false,
            harden_dnssec_stripped: false,
            forwarding: false,
            forward_tls_upstream: false,
            register_dhcp: false,
            register_dhcp_static: false,
            register_system_host: false,
            rebind_protection: true,
            system_domain_local_zone_type: "transparent".into(),
            upstream_servers: upstream.clone(),
            host_overrides: Vec::new(),
            domain_overrides: Vec::new(),
            zones: Vec::new(),
            custom_options: None,
        };
        let Some(u) = self.section("unbound") else {
            self.err("unbound: DNS resolver section missing");
            return empty;
        };
        check_children(
            u,
            "unbound",
            &[
                ("enable", P::One),
                ("dnssec", P::One),
                ("forwarding", P::One),
                ("forward_tls_upstream", P::One),
                ("regdhcp", P::One),
                ("regdhcpstatic", P::One),
                ("hideidentity", P::One),
                ("hideversion", P::One),
                ("dnssecstripped", P::One),
                ("system_domain_local_zone_type", P::One),
                ("custom_options", P::One),
                ("hosts", P::Many),
                ("disable_auto_added_host_entries", P::One),
                ("active_interface", P::One),
                ("outgoing_interface", P::One),
                ("port", P::Default(&["", "53"])),
                ("tlsport", P::Default(&["", "853"])),
                ("sslport", P::Default(&["", "853"])),
                ("sslcertref", P::Ignore),
                ("enablessl", P::Flag),
                ("strictout", P::Flag),
                ("python", P::Flag),
                ("python_order", P::Ignore),
                ("python_script", P::Ignore),
                ("regovpnclients", P::Flag),
                ("regdhcpbackfill", P::Flag),
                ("prefetch", P::Flag),
                ("prefetchkey", P::Flag),
                ("aggressivensec", P::Flag),
                ("dnsrecordcache", P::Flag),
                ("serveexpired", P::Flag),
                ("qname-minimisation", P::Flag),
                ("qname-minimisation-strict", P::Flag),
                ("use_caps", P::Flag),
                ("dns64", P::Flag),
                ("dns64prefix", P::Value),
                ("dns64netbits", P::Value),
                ("domainoverrides", P::Many),
                ("acls", P::Value),
                ("disable_auto_added_access_control", P::Flag),
                ("always_add_short_names", P::Flag),
                ("msgcachesize", P::Default(&["", "4"])),
                ("outgoing_num_tcp", P::Default(&["", "10"])),
                ("incoming_num_tcp", P::Default(&["", "10"])),
                ("edns_buffer_size", P::Default(&["", "auto"])),
                ("num_queries_per_thread", P::Default(&["", "512"])),
                ("jostle_timeout", P::Default(&["", "200"])),
                ("cache_max_ttl", P::Default(&["", "86400"])),
                ("cache_min_ttl", P::Default(&["", "0"])),
                ("infra_keep_probing", P::Flag),
                ("infra_host_ttl", P::Default(&["", "900"])),
                ("infra_cache_numhosts", P::Default(&["", "10000"])),
                ("unwanted_reply_threshold", P::Default(&["", "disabled"])),
                ("log_verbosity", P::Default(&["", "0", "1"])),
                ("sorted", P::Ignore),
            ],
            true,
            self.issues,
        );
        if !has(u, "enable") {
            self.err("unbound: DNS resolver is disabled; it is required");
        }
        let active = txt(u, "active_interface");
        if !(active.is_empty()
            || active == "all"
            || active.split(',').all(|x| x == "lan" || x == "lo0"))
        {
            self.err(format!(
                "unbound/active_interface {active:?}: only LAN (and localhost) is supported"
            ));
        }
        if active == "all" {
            self.warn("unbound/active_interface \"all\": rendered as LAN + localhost; WAN queries are dropped by the firewall anyway");
        }
        let outgoing = txt(u, "outgoing_interface");
        if !(outgoing.is_empty() || outgoing == "all" || outgoing == "wan") {
            self.err(format!(
                "unbound/outgoing_interface {outgoing:?}: not supported"
            ));
        }
        let zone_type =
            opt_txt(u, "system_domain_local_zone_type").unwrap_or_else(|| "transparent".into());

        let mut host_overrides = Vec::new();
        for (idx, h) in els(u, "hosts").enumerate() {
            if let Some(o) = self.host_override(h, idx) {
                host_overrides.push(o);
            }
        }
        host_overrides.sort_by_key(|h| h.fqdn());

        let domain_overrides = self.domain_overrides(u);
        let custom_options = match opt_txt(u, "custom_options") {
            None => None,
            Some(b64) => self.custom_options(&b64, system),
        };

        Dns {
            dnssec: has(u, "dnssec"),
            hide_identity: has(u, "hideidentity"),
            hide_version: has(u, "hideversion"),
            harden_dnssec_stripped: has(u, "dnssecstripped"),
            forwarding: has(u, "forwarding"),
            forward_tls_upstream: has(u, "forward_tls_upstream"),
            register_dhcp: has(u, "regdhcp"),
            register_dhcp_static: has(u, "regdhcpstatic"),
            register_system_host: !has(u, "disable_auto_added_host_entries"),
            rebind_protection: !self
                .section("system")
                .and_then(|s| el(s, "webgui"))
                .is_some_and(|w| has(w, "nodnsrebindcheck")),
            system_domain_local_zone_type: zone_type,
            upstream_servers: upstream,
            host_overrides,
            domain_overrides,
            zones: Vec::new(),
            custom_options,
        }
    }

    /// pfSense `unbound/domainoverrides` (one element per domain + server).
    fn domain_overrides(&mut self, u: XNode<'a>) -> Vec<DomainOverride> {
        let mut by_domain: BTreeMap<String, DomainOverride> = BTreeMap::new();
        for (idx, x) in els(u, "domainoverrides").enumerate() {
            if crate::xml::is_blank(x) {
                continue;
            }
            let domain = txt(x, "domain").to_ascii_lowercase();
            let domain = domain.trim_end_matches('.').to_string();
            let who = format!("unbound/domainoverrides[{idx}] ({domain})");
            check_children(
                x,
                &who,
                &[
                    ("domain", P::One),
                    ("ip", P::One),
                    ("descr", P::One),
                    ("forward_tls_upstream", P::Flag),
                    ("tls_hostname", P::Value),
                ],
                true,
                self.issues,
            );
            if domain.ends_with(".arpa") || domain == "arpa" {
                self.err(format!(
                    "{who}: reverse-zone domain overrides are not supported"
                ));
                continue;
            }
            let raw = txt(x, "ip");
            let (ip_s, port) = match raw.split_once('@') {
                Some((ip, p)) => match p.parse::<u16>() {
                    Ok(p) if p > 0 => (ip.to_string(), Some(p)),
                    _ => {
                        self.err(format!("{who}: port in {raw:?} is not valid"));
                        continue;
                    }
                },
                None => (raw.clone(), None),
            };
            let ip = match ip_s.parse::<Ipv4Addr>() {
                Ok(ip) => ip,
                Err(_) => {
                    self.err(format!(
                        "{who}: server {raw:?} is not an IPv4 address (IPv6 is not supported)"
                    ));
                    continue;
                }
            };
            let entry = by_domain
                .entry(domain.clone())
                .or_insert_with(|| DomainOverride {
                    domain: domain.clone(),
                    servers: Vec::new(),
                    description: None,
                });
            entry.servers.push(ForwardServer { ip, port });
            if entry.description.is_none() {
                entry.description = descr(x, "descr");
            }
        }
        by_domain.into_values().collect()
    }

    fn host_override(&mut self, h: XNode<'a>, idx: usize) -> Option<HostOverride> {
        let host = txt(h, "host").to_ascii_lowercase();
        let domain = txt(h, "domain").to_ascii_lowercase();
        let who = format!("unbound/hosts[{idx}] ({})", fqdn(&host, &domain));
        check_children(
            h,
            &who,
            &[
                ("host", P::One),
                ("domain", P::One),
                ("ip", P::One),
                ("descr", P::One),
                ("aliases", P::One),
            ],
            true,
            self.issues,
        );
        let mut ips = Vec::new();
        for part in txt(h, "ip")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match part.parse::<IpAddr>() {
                Ok(ip) => ips.push(ip),
                Err(_) => self.err(format!("{who}: {part:?} is not an IP address")),
            }
        }
        let mut aliases = Vec::new();
        if let Some(a) = el(h, "aliases") {
            check_children(
                a,
                &format!("{who}/aliases"),
                &[("item", P::Many)],
                true,
                self.issues,
            );
            for item in els(a, "item") {
                check_children(
                    item,
                    &format!("{who}/aliases/item"),
                    &[
                        ("host", P::One),
                        ("domain", P::One),
                        ("description", P::One),
                    ],
                    true,
                    self.issues,
                );
                aliases.push(HostAlias {
                    host: txt(item, "host").to_ascii_lowercase(),
                    domain: txt(item, "domain").to_ascii_lowercase(),
                    description: descr(item, "description"),
                });
            }
        }
        aliases.sort_by_key(|a| a.fqdn());
        Some(HostOverride {
            host,
            domain,
            ips,
            description: descr(h, "descr"),
            aliases,
        })
    }

    fn custom_options(&mut self, b64: &str, _system: &System) -> Option<CustomOptions> {
        let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = match base64::engine::general_purpose::STANDARD.decode(compact) {
            Ok(b) => b,
            Err(e) => {
                self.err(format!("unbound/custom_options: not valid base64: {e}"));
                return None;
            }
        };
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) => {
                self.err("unbound/custom_options: decoded text is not UTF-8");
                return None;
            }
        };
        let out = custom_options::parse(&text);
        // Errors and warnings are reported by check::validate_state, which
        // re-parses the verbatim text; adding them here would duplicate them.
        Some(CustomOptions {
            verbatim: text,
            parsed: out.view,
        })
    }

    fn nat(&mut self) -> Nat {
        let mut nat = Nat {
            outbound_mode: "automatic".into(),
            outbound_mappings: Vec::new(),
            port_forwards: Vec::new(),
            reflection: false,
        };
        // NAT reflection: pfSense default writes disablenatreflection=yes.
        if let Some(s) = self.section("system") {
            if txt(s, "disablenatreflection") != "yes" {
                self.err("system/disablenatreflection: NAT reflection is enabled; only \"disabled\" is supported");
                nat.reflection = true;
            }
        }
        let Some(n) = self.section("nat") else {
            return nat;
        };
        check_children(
            n,
            "nat",
            &[
                ("outbound", P::One),
                ("rule", P::Many),
                ("separator", P::Ignore),
                ("onetoone", P::Value),
                ("npt", P::Value),
            ],
            true,
            self.issues,
        );
        if let Some(o) = el(n, "outbound") {
            check_children(
                o,
                "nat/outbound",
                &[("mode", P::One), ("rule", P::Many)],
                true,
                self.issues,
            );
            let mode = opt_txt(o, "mode").unwrap_or_else(|| "automatic".into());
            match mode.as_str() {
                "automatic" | "hybrid" => {}
                "advanced" => self.err("nat/outbound/mode \"advanced\" (manual outbound NAT) is not supported; use hybrid"),
                "disabled" => self.err("nat/outbound/mode \"disabled\": no outbound NAT is not supported"),
                m => self.err(format!("nat/outbound/mode {m:?} not understood")),
            }
            let rules: Vec<_> = els(o, "rule").collect();
            for (idx, r) in rules.into_iter().enumerate() {
                if let Some(m) = self.outbound_rule(r, idx) {
                    if mode == "automatic" {
                        self.warn(format!(
                            "nat/outbound/rule[{idx}] {}: ignored in automatic mode",
                            m.source
                        ));
                    } else {
                        nat.outbound_mappings.push(m);
                    }
                }
            }
            nat.outbound_mode = mode;
        }
        for (idx, r) in els(n, "rule").enumerate() {
            if let Some(pf) = self.port_forward(r, idx) {
                nat.port_forwards.push(pf);
            }
        }
        nat.port_forwards
            .sort_by_key(|p| (p.external_port, p.protocol));
        nat
    }

    fn outbound_rule(&mut self, r: XNode<'a>, idx: usize) -> Option<OutboundMapping> {
        let who = format!("nat/outbound/rule[{idx}] ({})", txt(r, "descr"));
        check_children(
            r,
            &who,
            &[
                ("source", P::One),
                ("destination", P::One),
                ("interface", P::One),
                ("protocol", P::One),
                ("staticnatport", P::One),
                ("disabled", P::One),
                ("descr", P::One),
                ("sourceport", P::One),
                ("dstport", P::Default(&[""])),
                ("natport", P::Default(&[""])),
                // "wanip" (2.8) and empty both mean the WAN interface address.
                ("target", P::Default(&["", "wanip"])),
                ("targetip", P::Default(&[""])),
                ("targetip_subnet", P::Default(&["", "0"])),
                ("poolopts", P::Default(&[""])),
                ("source_hash_key", P::Value),
                ("ipprotocol", P::Default(&["", "inet"])),
                ("nonat", P::Flag),
                ("nosync", P::Ignore),
                ("created", P::Ignore),
                ("updated", P::Ignore),
                ("tracker", P::Ignore),
            ],
            true,
            self.issues,
        );
        if has(r, "disabled") {
            self.warn(format!("{who}: disabled outbound mapping ignored"));
            return None;
        }
        if txt(r, "interface") != "wan" {
            self.err(format!("{who}: only WAN outbound mappings are supported"));
        }
        let src = el(r, "source");
        let network = src.map(|s| txt(s, "network")).unwrap_or_default();
        if let Some(s) = src {
            check_children(
                s,
                &format!("{who}/source"),
                &[("network", P::One)],
                true,
                self.issues,
            );
        }
        let source = if network.contains('/') {
            network.clone()
        } else {
            format!("{network}/32")
        };
        if parse_cidr(&source).is_none() {
            self.err(format!("{who}: source {network:?} is not an IPv4 network"));
        }
        match el(r, "destination") {
            Some(d) if elements(d).count() == 1 && has(d, "any") => {}
            _ => self.err(format!("{who}: only destination \"any\" is supported")),
        }
        let protocol = match txt(r, "protocol").as_str() {
            "" | "any" => None,
            "tcp" => Some(Protocol::Tcp),
            "udp" => Some(Protocol::Udp),
            "tcp/udp" => Some(Protocol::TcpUdp),
            p => {
                self.err(format!("{who}: protocol {p:?} not supported"));
                None
            }
        };
        let source_port = match opt_txt(r, "sourceport") {
            None => None,
            Some(p) => {
                if protocol.is_none() {
                    self.err(format!(
                        "{who}: a source port needs protocol tcp, udp or tcp/udp"
                    ));
                }
                self.port(&p, &who, "source port")
            }
        };
        Some(OutboundMapping {
            source,
            protocol,
            source_port,
            static_port: has(r, "staticnatport"),
            description: descr(r, "descr"),
        })
    }

    fn port_forward(&mut self, r: XNode<'a>, idx: usize) -> Option<PortForward> {
        let who = format!("nat/rule[{idx}] ({})", txt(r, "descr"));
        check_children(
            r,
            &who,
            &[
                ("source", P::One),
                ("destination", P::One),
                ("protocol", P::One),
                ("target", P::One),
                ("local-port", P::One),
                ("interface", P::One),
                ("descr", P::One),
                ("associated-rule-id", P::One),
                ("disabled", P::One),
                ("nordr", P::Flag),
                ("nosync", P::Ignore),
                ("natreflection", P::Default(&["", "disable"])),
                ("ipprotocol", P::Default(&["", "inet"])),
                ("poolopts", P::Default(&[""])),
                ("source_hash_key", P::Value),
                ("created", P::Ignore),
                ("updated", P::Ignore),
                ("tracker", P::Ignore),
            ],
            true,
            self.issues,
        );
        if has(r, "disabled") {
            self.warn(format!("{who}: disabled port forward ignored"));
            return None;
        }
        if txt(r, "interface") != "wan" {
            self.err(format!("{who}: only port forwards on WAN are supported"));
        }
        match el(r, "source") {
            Some(s) if elements(s).count() == 1 && has(s, "any") => {}
            _ => self.err(format!(
                "{who}: only source \"any\" is supported for port forwards"
            )),
        }
        let mut ext = None;
        match el(r, "destination") {
            Some(d) => {
                check_children(
                    d,
                    &format!("{who}/destination"),
                    &[("network", P::One), ("port", P::One)],
                    true,
                    self.issues,
                );
                if txt(d, "network") != "wanip" {
                    self.err(format!(
                        "{who}: destination must be the WAN address (wanip)"
                    ));
                }
                ext = self.port(&txt(d, "port"), &who, "destination port");
            }
            None => self.err(format!("{who}: destination missing")),
        }
        let protocol = match txt(r, "protocol").as_str() {
            "tcp" => Some(Protocol::Tcp),
            "udp" => Some(Protocol::Udp),
            "tcp/udp" => Some(Protocol::TcpUdp),
            p => {
                self.err(format!(
                    "{who}: protocol {p:?} not supported (tcp, udp, tcp/udp)"
                ));
                None
            }
        };
        let target = match txt(r, "target").parse::<Ipv4Addr>() {
            Ok(t) => Some(t),
            Err(_) => {
                self.err(format!(
                    "{who}: target {:?} is not an IPv4 address",
                    txt(r, "target")
                ));
                None
            }
        };
        let local = self.port(&txt(r, "local-port"), &who, "local-port");
        let filter = self.forward_filter(r, &who, protocol, target, local);
        Some(PortForward {
            protocol: protocol?,
            external_port: ext?,
            target: target?,
            target_port: local?,
            description: descr(r, "descr"),
            filter: filter?,
        })
    }

    /// Filter rules associated with a NAT redirect, by association id:
    /// (enabled, protocol, destination address, destination port, ways the
    /// rule differs from the only supported shape).
    #[allow(clippy::type_complexity)]
    fn associated_filter_rules(
        &mut self,
    ) -> BTreeMap<String, (bool, String, String, String, Vec<String>)> {
        let mut m = BTreeMap::new();
        if let Some(f) = self.section("filter") {
            for r in els(f, "rule") {
                if let Some(id) = opt_txt(r, "associated-rule-id") {
                    let dest = el(r, "destination");
                    m.insert(
                        id,
                        (
                            !has(r, "disabled"),
                            txt(r, "protocol"),
                            dest.map(|d| txt(d, "address")).unwrap_or_default(),
                            dest.map(|d| txt(d, "port")).unwrap_or_default(),
                            associated_rule_differences(r),
                        ),
                    );
                }
            }
        }
        m
    }

    /// pfSense filter rule association of an enabled redirect.
    fn forward_filter(
        &mut self,
        r: XNode<'a>,
        who: &str,
        protocol: Option<Protocol>,
        target: Option<Ipv4Addr>,
        local: Option<u16>,
    ) -> Option<ForwardFilter> {
        let assoc = txt(r, "associated-rule-id");
        match assoc.as_str() {
            "pass" => Some(ForwardFilter::Pass),
            "" => {
                self.err(format!(
                    "{who}: no filter rule association (pfSense \"None\"): traffic would need a separate WAN pass rule, which is not supported"
                ));
                None
            }
            id => {
                let rules = self.associated_filter_rules();
                match rules.get(id) {
                    None => {
                        self.err(format!(
                            "{who}: associated filter rule {id:?} does not exist; pfSense blocks this forward"
                        ));
                        None
                    }
                    Some((false, ..)) => {
                        self.err(format!(
                            "{who}: associated filter rule {id:?} is disabled; pfSense blocks this forward"
                        ));
                        None
                    }
                    Some((true, _, _, _, diffs)) if !diffs.is_empty() => {
                        self.err(format!(
                            "{who}: associated filter rule {id:?} is not a plain WAN pass of the redirect ({}); importing it would widen it",
                            diffs.join("; ")
                        ));
                        None
                    }
                    Some((true, proto, addr, port, _)) => {
                        let want_proto = protocol.map(|p| p.as_str()).unwrap_or_default();
                        let want_addr = target.map(|t| t.to_string()).unwrap_or_default();
                        let want_port = local.map(|p| p.to_string()).unwrap_or_default();
                        if proto != want_proto || *addr != want_addr || *port != want_port {
                            self.err(format!(
                                "{who}: associated filter rule {id:?} passes {proto} {addr}:{port}, not the redirect's {want_proto} {want_addr}:{want_port}"
                            ));
                            return None;
                        }
                        Some(ForwardFilter::AssociatedRule)
                    }
                }
            }
        }
    }

    fn port(&mut self, v: &str, who: &str, what: &str) -> Option<u16> {
        match v.parse::<u16>() {
            Ok(p) if p > 0 => Some(p),
            _ => {
                self.err(format!(
                    "{who}: {what} {v:?} is not a single port number (ranges and aliases are not supported)"
                ));
                None
            }
        }
    }

    fn ddns(&mut self) -> Vec<Ddns> {
        let mut out = Vec::new();
        let Some(d) = self.section("dyndnses") else {
            return out;
        };
        check_children(d, "dyndnses", &[("dyndns", P::Many)], true, self.issues);
        for (idx, x) in els(d, "dyndns").enumerate() {
            let who = format!("dyndnses/dyndns[{idx}] ({})", txt(x, "host"));
            check_children(
                x,
                &who,
                &[
                    ("type", P::One),
                    ("username", P::One),
                    ("password", P::One),
                    ("host", P::One),
                    ("domainname", P::One),
                    ("ttl", P::One),
                    ("proxied", P::One),
                    ("interface", P::One),
                    ("enable", P::One),
                    ("descr", P::Ignore),
                    ("id", P::Ignore),
                    ("verboselog", P::Ignore),
                    ("curl_ipresolve_v4", P::Ignore),
                    ("curl_ssl_verifypeer", P::Ignore),
                    ("curl_proxy", P::Ignore),
                    ("maxcacheage", P::Ignore),
                    ("force", P::Ignore),
                    ("wildcard", P::Flag),
                    ("mx", P::Value),
                    ("zoneid", P::Value),
                    ("resultmatch", P::Value),
                    ("updateurl", P::Value),
                    ("requestif", P::Default(&["", "wan"])),
                    ("check_ip_mode", P::Default(&["", "default"])),
                ],
                true,
                self.issues,
            );
            if !has(x, "enable") {
                self.warn(format!("{who}: disabled dynamic DNS entry ignored"));
                continue;
            }
            if txt(x, "type") != "cloudflare" {
                self.err(format!(
                    "{who}: provider {:?} is not supported (cloudflare)",
                    txt(x, "type")
                ));
                continue;
            }
            if txt(x, "interface") != "wan" {
                self.err(format!("{who}: only interface wan is supported"));
            }
            if txt(x, "password").is_empty() {
                self.err(format!("{who}: API token is empty"));
            }
            if opt_txt(x, "username").is_some() {
                // Never echo it: depending on the pfSense auth mode it is an
                // account e-mail or identifier paired with a global API key.
                self.warn(format!(
                    "{who}: username is set (value not shown) and is not carried over; the rendered updater authenticates only with the API token from Infisical (Bearer), so that secret must be an API token with DNS edit on the zone"
                ));
            }
            let ttl = match opt_txt(x, "ttl") {
                None => 1,
                Some(t) => t.parse::<u32>().unwrap_or_else(|_| {
                    self.err(format!("{who}: ttl {t:?} is not a number"));
                    1
                }),
            };
            out.push(Ddns {
                provider: "cloudflare".into(),
                host: txt(x, "host").to_ascii_lowercase(),
                domain: txt(x, "domainname").to_ascii_lowercase(),
                ttl,
                proxied: has(x, "proxied"),
                token_ref: CLOUDFLARE_DDNS_TOKEN_REF.into(),
            });
        }
        out.sort_by_key(|d| d.record_name());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::decode_entities;

    #[test]
    fn entities() {
        assert_eq!(decode_entities("A &mdash; B &amp; C"), "A - B & C");
        assert_eq!(decode_entities("&#39;x&#x27; &quot;q&quot;"), "'x' \"q\"");
        assert_eq!(
            decode_entities("AT&T & co; &unknown; &"),
            "AT&T & co; &unknown; &"
        );
    }
}

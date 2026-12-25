//! Turns a configuration into the files and commands that make a Linux box
//! a router: an nftables table, systemd-networkd units, and settings for
//! dnsmasq, hostapd and pppd.
//!
//! Nothing here touches the system. Every value has passed `validate::check`,
//! which is what makes plain interpolation safe.

use std::fmt::Write as _;
use std::path::Path;

use hearth_proto::net::{
    Action, Band, Config, Fallback, Proto, Rule, TunnelUse, WanMode, WifiSecurity, Zone,
    GUEST_BRIDGE, LAN_BRIDGE, TUNNEL_IFACE, VPN_IFACE,
};

use crate::tunnel;
use crate::validate::{guest_net, lan_net, protos, Net};

pub const TABLE: &str = "beacon";
/// The second access point's interface, for guests.
pub const GUEST_AP: &str = "wl-guest";
pub const PPP_IFACE: &str = "ppp0";
const HEADER: &str =
    "# Written by Beacon. Edits here are overwritten; change settings in Beacon instead.\n";

/// Everything one configuration turns into.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rendered {
    pub nftables: String,
    /// Rules that let home traffic past Docker's own forwarding policy.
    /// Loaded only on machines where Docker's chain exists.
    pub docker: String,
    /// File name and contents, for `/run/systemd/network`.
    pub networkd: Vec<(String, String)>,
    pub dnsmasq: String,
    pub hostapd: Option<String>,
    /// pppd's options file, when the provider wants PPPoE.
    pub pppd: Option<String>,
    /// sing-box's settings, when a remote server is used.
    pub tunnel: Option<String>,
    /// `tc` argument lists, run in order. Failures of `del` are expected.
    pub tc: Vec<Vec<String>>,
}

/// Whether there is anything to run: without an internet port and at least
/// one home port or Wi-Fi, the box is not a router yet.
pub fn active(config: &Config) -> bool {
    !config.wan.iface.is_empty() && (!config.lan.ifaces.is_empty() || config.wifi.enabled)
}

/// The interface internet traffic leaves through.
pub fn wan_dev(config: &Config) -> &str {
    if config.wan.mode == WanMode::Pppoe {
        PPP_IFACE
    } else {
        &config.wan.iface
    }
}

pub fn guest_on(config: &Config) -> bool {
    config.wifi.enabled && config.wifi.guest.enabled
}

/// The ways out to the internet, as nftables writes them: the provider's
/// port and, when it is used, the one to the remote server. What is said
/// about the internet is meant for both.
fn internet_devs(config: &Config) -> String {
    let wan = wan_dev(config);
    if config.tunnel.enabled {
        format!("{{ \"{wan}\", \"{TUNNEL_IFACE}\" }}")
    } else {
        format!("\"{wan}\"")
    }
}

fn zone_dev(config: &Config, zone: Zone) -> Option<String> {
    let quoted = |dev: &str| format!("\"{dev}\"");
    match zone {
        Zone::Home => Some(quoted(LAN_BRIDGE)),
        Zone::Internet => Some(internet_devs(config)),
        Zone::Guest => guest_on(config).then(|| quoted(GUEST_BRIDGE)),
        Zone::Vpn => config.vpn.enabled.then(|| quoted(VPN_IFACE)),
        Zone::Router => None,
    }
}

fn proto_word(proto: Proto) -> &'static str {
    match proto {
        Proto::Tcp => "tcp",
        Proto::Udp => "udp",
        Proto::Both => "{ tcp, udp }",
    }
}

/// `ruleset` for `paths.run`: `leases`, `dns.log` and `blocklist.conf` live there.
pub fn all(config: &Config, run: &Path) -> Rendered {
    if !active(config) {
        return Rendered::default();
    }
    Rendered {
        nftables: nftables(config),
        docker: docker(config),
        networkd: networkd(config),
        dnsmasq: dnsmasq(config, run, tunnel::carries_dns(config)),
        hostapd: config.wifi.enabled.then(|| hostapd(config)),
        pppd: (config.wan.mode == WanMode::Pppoe).then(|| pppd(config)),
        tunnel: config.tunnel.enabled.then(|| tunnel::settings(config)),
        tc: tc(config),
    }
}

// ---- nftables ---------------------------------------------------------------

/// A name as an nftables comment, which may be 128 bytes long. Names are
/// limited in letters, and a letter can take four bytes.
fn comment(name: &str) -> &str {
    let mut end = name.len().min(120);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

fn user_rule(config: &Config, rule: &Rule) -> Option<String> {
    let mut line = String::new();
    if let Some(dev) = zone_dev(config, rule.from) {
        write!(line, "iifname {dev} ").unwrap();
    } else {
        return None;
    }
    match rule.to {
        Zone::Router => {}
        zone => write!(line, "oifname {} ", zone_dev(config, zone)?).unwrap(),
    }
    if !rule.source.is_empty() {
        write!(line, "ip saddr {} ", rule.source).unwrap();
    }
    if !rule.dest.is_empty() {
        write!(line, "ip daddr {} ", rule.dest).unwrap();
    }
    match (rule.proto, rule.port) {
        (Some(proto), 0) => write!(line, "meta l4proto {} ", proto_word(proto)).unwrap(),
        (Some(Proto::Both), port) => {
            write!(line, "meta l4proto {{ tcp, udp }} th dport {port} ").unwrap()
        }
        (Some(proto), port) => write!(line, "{} dport {port} ", proto_word(proto)).unwrap(),
        (None, _) => {}
    }
    let verdict = match rule.action {
        Action::Allow => "accept",
        Action::Drop => "drop",
        Action::Reject => "reject",
    };
    write!(line, "{verdict} comment \"{}\"", comment(&rule.name)).unwrap();
    Some(line)
}

pub fn nftables(config: &Config) -> String {
    let wan = wan_dev(config);
    let lan = lan_net(config).cidr();
    let guest = guest_on(config);
    let vpn = config.vpn.enabled;
    let internet = internet_devs(config);
    let mut out = String::from(HEADER);
    // Replace the whole table in one transaction: declare it so the delete
    // cannot fail, delete it, then define it again.
    writeln!(
        out,
        "table inet {TABLE}\ndelete table inet {TABLE}\n\ntable inet {TABLE} {{"
    )
    .unwrap();

    let blocked: Vec<&str> = config
        .devices
        .iter()
        .filter(|rule| rule.blocked)
        .map(|rule| rule.mac.as_str())
        .collect();
    out.push_str("\tset blocked {\n\t\ttype ether_addr\n");
    if !blocked.is_empty() {
        writeln!(out, "\t\telements = {{ {} }}", blocked.join(", ")).unwrap();
    }
    out.push_str("\t}\n\n");
    out.push_str("\t# Devices in their bedtime. Beacon fills this by the clock.\n");
    out.push_str("\tset asleep {\n\t\ttype ether_addr\n\t}\n\n");
    for name in ["acct_down", "acct_up"] {
        writeln!(
            out,
            "\tset {name} {{\n\t\ttype ipv4_addr\n\t\tsize 4096\n\t\tflags dynamic\n\t}}\n"
        )
        .unwrap();
    }
    out.push_str("\tcounter wan_dropped {\n\t}\n\n");

    if config.tunnel.enabled {
        to_remote_server(config, &mut out);
    }

    // Per-device traffic, counted before anything is decided.
    out.push_str("\tchain account {\n\t\ttype filter hook forward priority -10; policy accept;\n");
    writeln!(
        out,
        "\t\tiifname {internet} ip daddr {lan} update @acct_down {{ ip daddr counter }}"
    )
    .unwrap();
    writeln!(
        out,
        "\t\toifname {internet} ip saddr {lan} update @acct_up {{ ip saddr counter }}"
    )
    .unwrap();
    out.push_str("\t}\n\n");

    // What may reach the router itself. Only the internet side and guests
    // are restricted; other interfaces, such as Docker's, are left alone.
    out.push_str("\tchain input {\n\t\ttype filter hook input priority filter; policy accept;\n");
    out.push_str("\t\tct state established,related accept\n\t\tct state invalid drop\n\t\tiifname \"lo\" accept\n");
    let to_router = config
        .firewall
        .rules
        .iter()
        .filter(|rule| rule.enabled && rule.to == Zone::Router);
    for rule in to_router {
        if let Some(line) = user_rule(config, rule) {
            writeln!(out, "\t\t{line}").unwrap();
        }
    }
    if guest {
        writeln!(
            out,
            "\t\tiifname \"{GUEST_BRIDGE}\" meta l4proto {{ tcp, udp }} th dport 53 accept"
        )
        .unwrap();
        writeln!(out, "\t\tiifname \"{GUEST_BRIDGE}\" udp dport 67 accept").unwrap();
        writeln!(out, "\t\tiifname \"{GUEST_BRIDGE}\" drop").unwrap();
    }
    writeln!(out, "\t\tiifname {internet} jump from_internet\n\t}}\n").unwrap();

    out.push_str("\tchain from_internet {\n");
    if config.wan.ping {
        out.push_str("\t\ticmp type echo-request accept\n");
    } else {
        out.push_str("\t\ticmpv6 type echo-request drop\n");
    }
    // IPv6 does not work without its control messages.
    out.push_str("\t\tmeta l4proto ipv6-icmp accept\n");
    out.push_str("\t\tudp sport 67 udp dport 68 accept\n\t\tudp dport 546 accept\n");
    if vpn {
        writeln!(out, "\t\tudp dport {} accept", config.vpn.port).unwrap();
    }
    out.push_str("\t\tcounter name wan_dropped drop\n\t}\n\n");

    // What may pass through.
    out.push_str(
        "\tchain forward {\n\t\ttype filter hook forward priority filter; policy accept;\n",
    );
    if config.wan.mode == WanMode::Pppoe {
        writeln!(
            out,
            "\t\toifname \"{wan}\" tcp flags syn tcp option maxseg size set rt mtu"
        )
        .unwrap();
    }
    // Device rules come first so they also cut connections already open.
    writeln!(out, "\t\tether saddr @blocked oifname {internet} reject").unwrap();
    writeln!(out, "\t\tether saddr @asleep oifname {internet} reject").unwrap();
    if config.tunnel.enabled {
        // What is meant for the remote server never leaves another way, also
        // on connections already open and while the server is away. The
        // tunnel carries no IPv6, so that is refused whatever was chosen.
        let what = match config.tunnel.fallback {
            Fallback::Block => "",
            Fallback::Direct => "meta nfproto ipv6 ",
        };
        writeln!(
            out,
            "\t\t{what}meta mark {} oifname \"{wan}\" reject",
            tunnel::MARK
        )
        .unwrap();
    }
    for rule in config
        .devices
        .iter()
        .filter(|rule| rule.limit_mbit > 0 && !rule.fixed_ip.is_empty())
    {
        // nftables counts in bytes: 1 Mb/s is 125 kB/s.
        let rate = rule.limit_mbit * 125;
        writeln!(
            out,
            "\t\tip saddr {} limit rate over {rate} kbytes/second drop",
            rule.fixed_ip
        )
        .unwrap();
        writeln!(
            out,
            "\t\tip daddr {} limit rate over {rate} kbytes/second drop",
            rule.fixed_ip
        )
        .unwrap();
    }
    let through = config
        .firewall
        .rules
        .iter()
        .filter(|rule| rule.enabled && rule.to != Zone::Router);
    for rule in through {
        if let Some(line) = user_rule(config, rule) {
            writeln!(out, "\t\t{line}").unwrap();
        }
    }
    out.push_str("\t\tct state established,related accept\n\t\tct state invalid drop\n");
    if guest {
        // Not for guests: they would get at the ports Docker publishes.
        writeln!(
            out,
            "\t\tiifname != \"{GUEST_BRIDGE}\" ct status dnat accept"
        )
        .unwrap();
    } else {
        out.push_str("\t\tct status dnat accept\n");
    }
    writeln!(out, "\t\tiifname \"{LAN_BRIDGE}\" accept").unwrap();
    if vpn {
        writeln!(out, "\t\tiifname \"{VPN_IFACE}\" accept").unwrap();
    }
    if guest {
        writeln!(
            out,
            "\t\tiifname \"{GUEST_BRIDGE}\" oifname {internet} accept"
        )
        .unwrap();
        writeln!(out, "\t\tiifname \"{GUEST_BRIDGE}\" reject").unwrap();
    }
    writeln!(
        out,
        "\t\tiifname {internet} counter name wan_dropped drop\n\t}}\n"
    )
    .unwrap();

    out.push_str(
        "\tchain prerouting {\n\t\ttype nat hook prerouting priority dstnat; policy accept;\n",
    );
    for forward in config.firewall.forwards.iter().filter(|f| f.enabled) {
        for proto in protos(forward.proto) {
            writeln!(
                out,
                "\t\tiifname \"{wan}\" {} dport {} dnat ip to {}:{} comment \"{}\"",
                proto_word(*proto),
                forward.port,
                forward.to,
                forward.to_port,
                comment(&forward.name)
            )
            .unwrap();
        }
    }
    out.push_str("\t}\n\n");
    out.push_str(
        "\tchain postrouting {\n\t\ttype nat hook postrouting priority srcnat; policy accept;\n",
    );
    // IPv4 only: the provider's IPv6 addresses are routed as they are.
    writeln!(
        out,
        "\t\tmeta nfproto ipv4 oifname {internet} masquerade\n\t}}\n}}"
    )
    .unwrap();
    out
}

/// Marks what goes to the remote server. Routing sends marked traffic there;
/// see `tunnel::steer`.
fn to_remote_server(config: &Config, out: &mut String) {
    let mark = tunnel::MARK;
    let everyone = config.tunnel.who == TunnelUse::Everyone;
    if !everyone {
        let chosen: Vec<&str> = config
            .devices
            .iter()
            .filter(|rule| rule.tunnel)
            .map(|rule| rule.mac.as_str())
            .collect();
        out.push_str("\tset tunnelled {\n\t\ttype ether_addr\n");
        if !chosen.is_empty() {
            writeln!(out, "\t\telements = {{ {} }}", chosen.join(", ")).unwrap();
        }
        out.push_str("\t}\n\n");
    }
    out.push_str(
        "\tchain tunnel {\n\t\ttype filter hook prerouting priority mangle; policy accept;\n",
    );
    // Answers go back the way the question came, as for a port forward.
    out.push_str("\t\tct direction reply return\n");
    // Networks the person has given a route of their own.
    for route in config.routes.iter().filter(|r| r.enabled) {
        writeln!(out, "\t\tip daddr {} return", route.dest).unwrap();
    }
    if everyone {
        writeln!(out, "\t\tiifname \"{LAN_BRIDGE}\" meta mark set {mark}").unwrap();
        if config.vpn.enabled {
            writeln!(out, "\t\tiifname \"{VPN_IFACE}\" meta mark set {mark}").unwrap();
        }
    } else {
        writeln!(
            out,
            "\t\tiifname \"{LAN_BRIDGE}\" ether saddr @tunnelled meta mark set {mark}"
        )
        .unwrap();
    }
    if config.tunnel.guests && guest_on(config) {
        writeln!(out, "\t\tiifname \"{GUEST_BRIDGE}\" meta mark set {mark}").unwrap();
    }
    out.push_str("\t}\n\n");
}

/// Docker sets the kernel's forwarding policy to drop, which would stop a
/// router routing. Its `DOCKER-USER` chain is the documented place to let
/// other traffic through; ours is a chain it jumps to.
pub fn docker(config: &Config) -> String {
    let mut devs = vec![LAN_BRIDGE];
    if guest_on(config) {
        devs.push(GUEST_BRIDGE);
    }
    if config.vpn.enabled {
        devs.push(VPN_IFACE);
    }
    let set = devs
        .iter()
        .map(|d| format!("\"{d}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{HEADER}add chain ip filter BEACON\nflush chain ip filter BEACON\n\
         add rule ip filter BEACON iifname {{ {set} }} accept\n\
         add rule ip filter BEACON oifname {{ {set} }} accept\n"
    )
}

// ---- systemd-networkd -------------------------------------------------------

/// Unit files, named so they sort before a distribution's own.
pub fn networkd(config: &Config) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let lan = lan_net(config);
    let wan = &config.wan;

    let mut unit = format!(
        "{HEADER}[Match]\nName={}\n\n[Link]\nMTUBytes={}\n",
        wan.iface, wan.mtu
    );
    if !wan.mac.is_empty() {
        writeln!(unit, "MACAddress={}", wan.mac).unwrap();
    }
    unit.push_str("\n[Network]\n");
    match wan.mode {
        WanMode::Dhcp => {
            writeln!(unit, "DHCP={}", if wan.ipv6 { "yes" } else { "ipv4" }).unwrap();
        }
        WanMode::Static => {
            writeln!(unit, "Address={}\nGateway={}", wan.address, wan.gateway).unwrap();
            for server in &config.dns.upstream {
                writeln!(unit, "DNS={server}").unwrap();
            }
        }
        // pppd brings up ppp0 on top; the port itself carries no address.
        WanMode::Pppoe => unit.push_str("LinkLocalAddressing=no\n"),
    }
    if wan.mode != WanMode::Pppoe {
        writeln!(unit, "IPv6AcceptRA={}", if wan.ipv6 { "yes" } else { "no" }).unwrap();
    }
    let on_wan_side = |via: &str| via.parse().map(|ip| !lan.contains(ip)).unwrap_or(false);
    for route in config
        .routes
        .iter()
        .filter(|r| r.enabled && on_wan_side(&r.via))
    {
        writeln!(
            unit,
            "\n[Route]\nDestination={}\nGateway={}",
            route.dest, route.via
        )
        .unwrap();
    }
    files.push(("10-beacon-wan.network".to_owned(), unit));

    let bridge = |name: &str| format!("{HEADER}[NetDev]\nName={name}\nKind=bridge\n");
    files.push(("10-beacon-lan.netdev".to_owned(), bridge(LAN_BRIDGE)));
    let mut unit = format!(
        "{HEADER}[Match]\nName={LAN_BRIDGE}\n\n[Network]\nAddress={}/{}\nConfigureWithoutCarrier=yes\n",
        config.lan.address, config.lan.prefix
    );
    if wan.ipv6 && wan.mode != WanMode::Pppoe {
        // Share the provider's IPv6 prefix with the house.
        unit.push_str("IPv6SendRA=yes\nDHCPPrefixDelegation=yes\n");
        // Without this it also passes on the provider's DNS servers, and
        // devices that use those get around the blocking. They have the
        // router for DNS from their IPv4 address.
        unit.push_str("\n[IPv6SendRA]\nEmitDNS=no\n");
    }
    for route in config
        .routes
        .iter()
        .filter(|r| r.enabled && !on_wan_side(&r.via))
    {
        writeln!(
            unit,
            "\n[Route]\nDestination={}\nGateway={}",
            route.dest, route.via
        )
        .unwrap();
    }
    files.push(("10-beacon-lan.network".to_owned(), unit));
    for port in &config.lan.ifaces {
        files.push((
            format!("10-beacon-port-{port}.network"),
            format!("{HEADER}[Match]\nName={port}\n\n[Network]\nBridge={LAN_BRIDGE}\n"),
        ));
    }

    if guest_on(config) {
        files.push(("10-beacon-guest.netdev".to_owned(), bridge(GUEST_BRIDGE)));
        files.push((
            "10-beacon-guest.network".to_owned(),
            format!(
                "{HEADER}[Match]\nName={GUEST_BRIDGE}\n\n[Network]\nAddress={}/24\nConfigureWithoutCarrier=yes\n",
                config.wifi.guest.address
            ),
        ));
    }

    if config.vpn.enabled {
        let vpn = &config.vpn;
        let mut unit = format!(
            "{HEADER}[NetDev]\nName={VPN_IFACE}\nKind=wireguard\n\n[WireGuard]\nListenPort={}\nPrivateKey={}\n",
            vpn.port, vpn.private_key
        );
        for peer in vpn.peers.iter().filter(|p| p.enabled) {
            writeln!(
                unit,
                "\n# {}\n[WireGuardPeer]\nPublicKey={}\nAllowedIPs={}/32",
                peer.name, peer.public_key, peer.address
            )
            .unwrap();
        }
        // The key is in this file: `secret_file` keeps it from other users.
        files.push(("10-beacon-vpn.netdev".to_owned(), unit));
        files.push((
            "10-beacon-vpn.network".to_owned(),
            format!(
                "{HEADER}[Match]\nName={VPN_IFACE}\n\n[Network]\nAddress={}/24\n",
                vpn.address
            ),
        ));
    }
    files
}

/// Files that hold a key and must not be world-readable.
pub fn secret_file(name: &str) -> bool {
    name == "10-beacon-vpn.netdev"
}

// ---- dnsmasq ----------------------------------------------------------------

fn pool(out: &mut String, tag: &str, net: Net, start: &str, end: &str, hours: u32) {
    writeln!(
        out,
        "dhcp-range=set:{tag},{start},{end},{},{hours}h",
        net.mask()
    )
    .unwrap();
    writeln!(out, "dhcp-option=tag:{tag},option:router,{}", net.addr).unwrap();
    writeln!(out, "dhcp-option=tag:{tag},option:dns-server,{}", net.addr).unwrap();
}

/// Addresses 100 to 200 of a /24, for the guest network, or 2 to 99 when
/// the router itself is among those.
fn guest_pool(net: Net) -> (String, String) {
    let base = u32::from(net.base());
    let at = |host: u32| std::net::Ipv4Addr::from(base + host).to_string();
    if (100..=200).contains(&(u32::from(net.addr) - base)) {
        (at(2), at(99))
    } else {
        (at(100), at(200))
    }
}

/// With `far`, names are looked up through the remote server.
pub fn dnsmasq(config: &Config, run: &Path, far: bool) -> String {
    let lan = lan_net(config);
    let domain = &config.lan.domain;
    let mut out = String::from(HEADER);
    // Listen on the home side only, and leave the machine's own resolver alone.
    writeln!(out, "interface={LAN_BRIDGE}").unwrap();
    if guest_on(config) {
        writeln!(out, "interface={GUEST_BRIDGE}").unwrap();
    }
    if config.vpn.enabled {
        // Devices on the VPN use the router for names too.
        writeln!(out, "interface={VPN_IFACE}").unwrap();
    }
    out.push_str("except-interface=lo\nbind-dynamic\n");
    // dnsmasq must write the lease file and log in Beacon's own folder.
    out.push_str("user=root\n");
    out.push_str("domain-needed\nbogus-priv\nno-resolv\nno-hosts\ncache-size=10000\n");
    if far {
        writeln!(out, "server=127.0.0.1#{}", tunnel::DNS_PORT).unwrap();
    } else {
        for server in &config.dns.upstream {
            writeln!(out, "server={server}").unwrap();
        }
    }
    writeln!(out, "domain={domain}\nlocal=/{domain}/\nexpand-hosts").unwrap();
    writeln!(out, "host-record=router.{domain},{}", lan.addr).unwrap();
    for record in &config.dns.records {
        writeln!(out, "host-record={},{}", record.name, record.ip).unwrap();
    }
    for name in &config.dns.deny {
        writeln!(out, "address=/{name}/#").unwrap();
    }
    if config.dns.block_ads || config.dns.block_adult || !config.dns.lists.is_empty() {
        writeln!(out, "conf-file={}", run.join("blocklist.conf").display()).unwrap();
    }
    // A blocked name takes everything under it along. An allowed one under
    // it is asked for as usual: the more exact setting wins.
    for name in &config.dns.allow {
        if !config.dns.deny.contains(name) {
            writeln!(out, "server=/{name}/#").unwrap();
        }
    }
    writeln!(
        out,
        "log-queries\nlog-facility={}",
        run.join("dns.log").display()
    )
    .unwrap();

    if config.dhcp.enabled {
        out.push_str("dhcp-authoritative\n");
        writeln!(out, "dhcp-leasefile={}", run.join("leases").display()).unwrap();
        pool(
            &mut out,
            "home",
            lan,
            &config.dhcp.start,
            &config.dhcp.end,
            config.dhcp.lease_hours,
        );
        writeln!(out, "dhcp-option=tag:home,option:domain-name,{domain}").unwrap();
        for rule in config.devices.iter().filter(|r| !r.fixed_ip.is_empty()) {
            writeln!(out, "dhcp-host={},{}", rule.mac, rule.fixed_ip).unwrap();
        }
        if guest_on(config) {
            let net = guest_net(config);
            let (start, end) = guest_pool(net);
            pool(&mut out, "guest", net, &start, &end, 2);
        }
    }
    out
}

// ---- hostapd ----------------------------------------------------------------

fn security(out: &mut String, security: WifiSecurity, password: &str) {
    let (mgmt, mfp) = match security {
        WifiSecurity::Wpa2 => ("WPA-PSK", 0),
        WifiSecurity::Wpa3 => ("SAE", 2),
        WifiSecurity::Mixed => ("WPA-PSK SAE", 1),
    };
    writeln!(
        out,
        "wpa=2\nwpa_key_mgmt={mgmt}\nrsn_pairwise=CCMP\nieee80211w={mfp}"
    )
    .unwrap();
    if security != WifiSecurity::Wpa2 {
        out.push_str("sae_require_mfp=1\n");
    }
    writeln!(out, "wpa_passphrase={password}").unwrap();
}

/// Whether the 40 MHz partner channel sits above the primary one.
fn partner_above(band: Band, channel: u16) -> bool {
    match band {
        Band::G2 => channel <= 7,
        // 5 GHz pairs are fixed: 36+40, 44+48, 149+153, 157+161.
        Band::G5 => matches!(channel, 36 | 44 | 149 | 157),
    }
}

/// The centre channel of the 80 MHz block a 5 GHz channel belongs to.
fn centre_80(channel: u16) -> u16 {
    if channel < 100 {
        42
    } else {
        155
    }
}

pub fn hostapd(config: &Config) -> String {
    let wifi = &config.wifi;
    let mut out = String::from(HEADER);
    writeln!(
        out,
        "interface={}\nbridge={LAN_BRIDGE}\ndriver=nl80211",
        wifi.iface
    )
    .unwrap();
    writeln!(out, "ssid={}\nutf8_ssid=1", wifi.ssid).unwrap();
    writeln!(out, "country_code={}\nieee80211d=1", wifi.country).unwrap();
    writeln!(
        out,
        "hw_mode={}\nchannel={}",
        if wifi.band == Band::G2 { "g" } else { "a" },
        wifi.channel
    )
    .unwrap();
    out.push_str("ieee80211n=1\nwmm_enabled=1\n");
    if wifi.width >= 40 {
        let sign = if partner_above(wifi.band, wifi.channel) {
            '+'
        } else {
            '-'
        };
        writeln!(out, "ht_capab=[HT40{sign}][SHORT-GI-20][SHORT-GI-40]").unwrap();
    }
    if wifi.band == Band::G5 {
        out.push_str("ieee80211ac=1\n");
        if wifi.width == 80 {
            writeln!(
                out,
                "vht_oper_chwidth=1\nvht_oper_centr_freq_seg0_idx={}",
                centre_80(wifi.channel)
            )
            .unwrap();
        } else {
            out.push_str("vht_oper_chwidth=0\n");
        }
    }
    writeln!(out, "ignore_broadcast_ssid={}", u8::from(wifi.hidden)).unwrap();
    security(&mut out, wifi.security, &wifi.password);
    if wifi.guest.enabled {
        writeln!(
            out,
            "\nbss={GUEST_AP}\nbridge={GUEST_BRIDGE}\nssid={}\nutf8_ssid=1",
            wifi.guest.ssid
        )
        .unwrap();
        // Guests cannot see each other either.
        out.push_str("ap_isolate=1\n");
        security(&mut out, wifi.security, &wifi.guest.password);
    }
    out
}

// ---- pppd and tc ------------------------------------------------------------

/// One word in a pppd options file.
fn ppp_word(word: &str) -> String {
    format!("\"{}\"", word.replace('\\', "\\\\"))
}

pub fn pppd(config: &Config) -> String {
    let wan = &config.wan;
    // "nic-" says it is a port, whatever it is called.
    let nic = format!("nic-{}", wan.iface);
    let (user, password) = (ppp_word(&wan.username), ppp_word(&wan.password));
    let mut args: Vec<&str> = vec![
        "plugin",
        "pppoe.so",
        &nic,
        "user",
        &user,
        "password",
        &password,
        "ifname",
        PPP_IFACE,
        "noauth",
        "defaultroute",
        "persist",
        "maxfail",
        "0",
        "nodetach",
        "noipdefault",
        "hide-password",
        "lcp-echo-interval",
        "10",
        "lcp-echo-failure",
        "3",
    ];
    // PPPoE takes 8 bytes of every packet.
    let mtu = wan.mtu.min(1492).to_string();
    args.extend(["mtu", &mtu, "mru", &mtu]);
    if wan.ipv6 {
        args.push("+ipv6");
    }
    format!("{HEADER}{}\n", args.join("\n"))
}

pub fn tc(config: &Config) -> Vec<Vec<String>> {
    let wan = wan_dev(config);
    let line = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    if !config.qos.enabled {
        return vec![
            line(&["qdisc", "del", "dev", wan, "root"]),
            line(&["qdisc", "del", "dev", LAN_BRIDGE, "root"]),
        ];
    }
    // Shape a little under the line's speed so the queue forms here, where
    // it can be shared fairly, and not in the provider's equipment.
    let rate = |mbit: u32| format!("{}kbit", mbit * 950);
    vec![
        line(&[
            "qdisc",
            "replace",
            "dev",
            wan,
            "root",
            "cake",
            "bandwidth",
            &rate(config.qos.up_mbit),
            "nat",
        ]),
        line(&[
            "qdisc",
            "replace",
            "dev",
            LAN_BRIDGE,
            "root",
            "cake",
            "bandwidth",
            &rate(config.qos.down_mbit),
        ]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearth_proto::net::{Forward, Peer, Route};

    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn router() -> Config {
        let mut config = Config::default();
        config.wan.iface = "enp1s0".into();
        config.lan.ifaces = vec!["enp2s0".into(), "enp3s0".into()];
        config
    }

    fn full() -> Config {
        let mut config = router();
        config.wifi.enabled = true;
        config.wifi.iface = "wlan0".into();
        config.wifi.password = "correct horse".into();
        config.wifi.country = "DE".into();
        config.wifi.guest.enabled = true;
        config.wifi.guest.password = "guests only".into();
        config.vpn.enabled = true;
        config.vpn.private_key = KEY.into();
        config.vpn.public_key = KEY.into();
        config.vpn.peers.push(Peer {
            id: 1,
            name: "Phone".into(),
            public_key: KEY.into(),
            address: "10.8.0.2".into(),
            enabled: true,
        });
        config.firewall.forwards.push(Forward {
            id: 2,
            name: "Jellyfin".into(),
            proto: Proto::Both,
            port: 8096,
            to: "192.168.1.10".into(),
            to_port: 8096,
            enabled: true,
        });
        config.firewall.rules.push(Rule {
            id: 3,
            name: "Camera stays home".into(),
            action: Action::Drop,
            from: Zone::Home,
            to: Zone::Internet,
            source: "192.168.1.80".into(),
            enabled: true,
            ..Rule::default()
        });
        config.firewall.rules.push(Rule {
            id: 4,
            name: "SSH from outside".into(),
            action: Action::Allow,
            from: Zone::Internet,
            to: Zone::Router,
            proto: Some(Proto::Tcp),
            port: 22,
            enabled: true,
            ..Rule::default()
        });
        let rule = config.rule_mut("aa:bb:cc:00:11:22");
        rule.blocked = true;
        let rule = config.rule_mut("aa:bb:cc:00:11:33");
        rule.fixed_ip = "192.168.1.42".into();
        rule.limit_mbit = 8;
        config.dns.block_ads = true;
        config.dns.deny = vec!["ads.example".into()];
        config.qos.enabled = true;
        config.qos.down_mbit = 100;
        config.qos.up_mbit = 20;
        config.routes.push(Route {
            id: 5,
            dest: "10.20.0.0/16".into(),
            via: "192.168.1.2".into(),
            enabled: true,
        });
        crate::validate::check(config).unwrap()
    }

    #[test]
    fn nothing_is_rendered_until_ports_are_chosen() {
        assert_eq!(
            all(&Config::default(), Path::new("/run")),
            Rendered::default()
        );
        assert!(active(&router()));
    }

    #[test]
    fn the_firewall_closes_the_internet_side_and_opens_what_was_asked() {
        let text = nftables(&full());
        // Replaced as one transaction.
        assert!(text.contains("table inet beacon\ndelete table inet beacon\n"));
        assert!(text.contains("elements = { aa:bb:cc:00:11:22 }"));
        assert!(text.contains("meta nfproto ipv4 oifname \"enp1s0\" masquerade"));
        assert!(text.contains(
            "iifname \"enp1s0\" tcp dport 8096 dnat ip to 192.168.1.10:8096 comment \"Jellyfin\""
        ));
        assert!(text.contains("iifname \"enp1s0\" udp dport 8096 dnat ip to 192.168.1.10:8096"));
        assert!(text.contains("udp dport 51820 accept"));
        assert!(
            text.contains("iifname \"enp1s0\" tcp dport 22 accept comment \"SSH from outside\"")
        );
        assert!(text.contains("iifname \"br-lan\" oifname \"enp1s0\" ip saddr 192.168.1.80 drop comment \"Camera stays home\""));
        assert!(text.contains("ip saddr 192.168.1.42 limit rate over 1000 kbytes/second drop"));
        assert!(text.contains("iifname \"br-guest\" reject"));
        // Pings are not answered unless asked for.
        assert!(!text.contains("icmp type echo-request accept"));
        // The person's drop rule is checked before open connections are waved through.
        let rule = text.find("Camera stays home").unwrap();
        let chain = text.find("chain forward").unwrap();
        let established = chain + text[chain..].find("ct state established").unwrap();
        assert!(rule < established);
        // The catch-all drop is the forward chain's last rule.
        let end = chain + text[chain..].find("\t}").unwrap();
        assert!(text[chain..end]
            .trim_end()
            .ends_with("iifname \"enp1s0\" counter name wan_dropped drop"));
        assert_eq!(text.matches('{').count(), text.matches('}').count());
    }

    #[test]
    fn pppoe_moves_the_internet_to_ppp0() {
        let mut config = router();
        config.wan.mode = WanMode::Pppoe;
        config.wan.username = "user@isp".into();
        config.wan.password = "secret".into();
        let text = nftables(&config);
        assert!(text.contains("oifname \"ppp0\" masquerade"));
        assert!(text.contains("maxseg size set rt mtu"));
        let options = pppd(&config);
        assert!(options.contains("\nuser\n\"user@isp\"\n"));
        assert!(options.contains("\nmtu\n1492\n"));
        config.wan.password = "a\\b c".into();
        assert!(pppd(&config).contains("\npassword\n\"a\\\\b c\"\n"));
        let units = networkd(&config);
        assert!(units[0].1.contains("LinkLocalAddressing=no") && !units[0].1.contains("DHCP="));
    }

    #[test]
    fn guests_do_not_reach_what_docker_publishes() {
        let text = nftables(&full());
        assert!(text.contains("iifname != \"br-guest\" ct status dnat accept"));
        assert!(nftables(&router()).contains("\t\tct status dnat accept"));
    }

    #[test]
    fn a_long_name_fits_in_a_comment() {
        let mut config = full();
        config.firewall.rules[0].name = "\u{1f600}".repeat(60);
        let text = nftables(&config);
        assert!(text.contains(&format!("comment \"{}\"", "\u{1f600}".repeat(30))));
        assert_eq!(comment("Jellyfin"), "Jellyfin");
    }

    #[test]
    fn blocking_holds_over_ipv6_and_allowed_names_get_through() {
        let mut config = full();
        config.wan.ipv6 = true;
        let units = networkd(&config);
        let lan = &units.iter().find(|(n, _)| n == "10-beacon-lan.network").unwrap().1;
        assert!(lan.contains("[IPv6SendRA]\nEmitDNS=no"));
        config.dns.deny = vec!["example.com".into(), "both.example".into()];
        config.dns.allow = vec!["ok.example.com".into(), "both.example".into()];
        let text = dnsmasq(&config, Path::new("/run/beacon"), false);
        assert!(text.contains("\nserver=/ok.example.com/#\n"));
        assert!(!text.contains("server=/both.example/"));
    }

    #[test]
    fn guests_never_get_the_routers_own_address() {
        let pool = |addr: [u8; 4]| guest_pool(Net::new(addr.into(), 24));
        assert_eq!(pool([192, 168, 9, 1]).0, "192.168.9.100");
        assert_eq!(pool([192, 168, 9, 150]), ("192.168.9.2".into(), "192.168.9.99".into()));
    }

    #[test]
    fn networkd_units_cover_every_interface() {
        let units = networkd(&full());
        let names: Vec<&str> = units.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "10-beacon-wan.network",
                "10-beacon-lan.netdev",
                "10-beacon-lan.network",
                "10-beacon-port-enp2s0.network",
                "10-beacon-port-enp3s0.network",
                "10-beacon-guest.netdev",
                "10-beacon-guest.network",
                "10-beacon-vpn.netdev",
                "10-beacon-vpn.network",
            ]
        );
        let text = |name: &str| &units.iter().find(|(n, _)| n == name).unwrap().1;
        assert!(text("10-beacon-wan.network").contains("DHCP=yes"));
        let lan = text("10-beacon-lan.network");
        assert!(lan.contains("Address=192.168.1.1/24") && lan.contains("DHCPPrefixDelegation=yes"));
        // A route through a home device belongs to the home side.
        assert!(lan.contains("Destination=10.20.0.0/16\nGateway=192.168.1.2"));
        assert!(text("10-beacon-port-enp3s0.network").contains("Bridge=br-lan"));
        let vpn = text("10-beacon-vpn.netdev");
        assert!(vpn.contains("ListenPort=51820") && vpn.contains("AllowedIPs=10.8.0.2/32"));
        assert!(secret_file("10-beacon-vpn.netdev") && !secret_file("10-beacon-lan.netdev"));
    }

    #[test]
    fn dnsmasq_hands_out_addresses_and_blocks() {
        let text = dnsmasq(&full(), Path::new("/var/lib/beacon/run"), false);
        assert!(text
            .contains("interface=br-lan\ninterface=br-guest\ninterface=wg0\nexcept-interface=lo"));
        assert!(text.contains("server=9.9.9.9\nserver=1.1.1.1"));
        assert!(text.contains("dhcp-range=set:home,192.168.1.50,192.168.1.250,255.255.255.0,12h"));
        assert!(text.contains("dhcp-option=tag:home,option:router,192.168.1.1"));
        assert!(text.contains("dhcp-host=aa:bb:cc:00:11:33,192.168.1.42"));
        assert!(text.contains("dhcp-range=set:guest,192.168.9.100,192.168.9.200,255.255.255.0,2h"));
        assert!(text.contains("address=/ads.example/#"));
        assert!(text.contains("conf-file=/var/lib/beacon/run/blocklist.conf"));
        assert!(text.contains("dhcp-leasefile=/var/lib/beacon/run/leases"));
        // With blocking off there is no blocklist to include.
        assert!(!dnsmasq(&router(), Path::new("/r"), false).contains("conf-file="));
    }

    #[test]
    fn hostapd_matches_band_width_and_security() {
        let text = hostapd(&full());
        assert!(text.starts_with(HEADER));
        assert!(text.contains("interface=wlan0\nbridge=br-lan"));
        assert!(text.contains("hw_mode=a\nchannel=36"));
        assert!(text.contains("ht_capab=[HT40+]"));
        assert!(text.contains("vht_oper_centr_freq_seg0_idx=42"));
        assert!(text.contains("wpa_key_mgmt=WPA-PSK SAE") && text.contains("ieee80211w=1"));
        assert!(text.contains("bss=wl-guest\nbridge=br-guest\nssid=Guests"));
        assert!(text.contains("ap_isolate=1"));

        let mut config = full();
        config.wifi.guest.enabled = false;
        config.wifi.band = Band::G2;
        config.wifi.channel = 11;
        config.wifi.width = 40;
        config.wifi.security = WifiSecurity::Wpa3;
        let text = hostapd(&config);
        assert!(text.contains("hw_mode=g\nchannel=11") && text.contains("[HT40-]"));
        assert!(!text.contains("ieee80211ac") && !text.contains("bss="));
        assert!(text.contains("wpa_key_mgmt=SAE\n") && text.contains("ieee80211w=2"));
        assert_eq!(centre_80(157), 155);
    }

    #[test]
    fn fair_sharing_shapes_both_directions() {
        let on = tc(&full());
        assert_eq!(
            on[0].join(" "),
            "qdisc replace dev enp1s0 root cake bandwidth 19000kbit nat"
        );
        assert_eq!(
            on[1].join(" "),
            "qdisc replace dev br-lan root cake bandwidth 95000kbit"
        );
        assert_eq!(tc(&router())[0].join(" "), "qdisc del dev enp1s0 root");
    }

    #[test]
    fn docker_gets_a_chain_of_our_own() {
        let text = docker(&full());
        assert!(text.contains("flush chain ip filter BEACON"));
        assert!(text.contains("iifname { \"br-lan\", \"br-guest\", \"wg0\" } accept"));
    }

    /// A router that sends everything through a server.
    fn tunnelled() -> Config {
        let mut config = router();
        config.tunnel.enabled = true;
        config
    }

    #[test]
    fn without_a_remote_server_nothing_is_marked() {
        let text = nftables(&router());
        assert!(!text.contains(tunnel::MARK) && !text.contains(TUNNEL_IFACE));
        assert_eq!(all(&router(), Path::new("/r")).tunnel, None);
    }

    #[test]
    fn what_goes_to_the_remote_server_cannot_leave_another_way() {
        let mut config = tunnelled();
        config.vpn.enabled = true;
        config.routes = vec![Route {
            id: 1,
            dest: "10.20.0.0/16".into(),
            via: "192.168.1.2".into(),
            enabled: true,
        }];
        let text = nftables(&config);
        assert!(text.contains("iifname \"br-lan\" meta mark set 0xbea"));
        assert!(text.contains("iifname \"wg0\" meta mark set 0xbea"));
        assert!(text.contains("ip daddr 10.20.0.0/16 return"));
        // Before anything is accepted, open connections included.
        let refuse = text
            .find("\t\tmeta mark 0xbea oifname \"enp1s0\" reject")
            .unwrap();
        let forward = text.find("chain forward").unwrap();
        let accept = forward + text[forward..].find("accept\n\t\tct state invalid").unwrap();
        assert!(forward < refuse && refuse < accept);

        config.tunnel.fallback = Fallback::Direct;
        let text = nftables(&config);
        assert!(!text.contains("\t\tmeta mark 0xbea oifname"));
        assert!(text.contains("meta nfproto ipv6 meta mark 0xbea oifname \"enp1s0\" reject"));
    }

    #[test]
    fn only_chosen_devices_are_marked_when_asked() {
        let mut config = tunnelled();
        config.tunnel.who = TunnelUse::Chosen;
        assert!(nftables(&config).contains("set tunnelled {\n\t\ttype ether_addr\n\t}"));
        config.rule_mut("aa:bb:cc:dd:ee:ff").tunnel = true;
        let text = nftables(&config);
        assert!(text.contains("elements = { aa:bb:cc:dd:ee:ff }"));
        assert!(text.contains("iifname \"br-lan\" ether saddr @tunnelled meta mark set 0xbea"));
        assert!(!text.contains("iifname \"br-lan\" meta mark set"));
    }

    #[test]
    fn rules_about_the_internet_hold_for_the_remote_server_too() {
        let mut config = tunnelled();
        config.firewall.rules = vec![Rule {
            id: 1,
            name: "Camera stays home".into(),
            action: Action::Drop,
            from: Zone::Home,
            to: Zone::Internet,
            source: "192.168.1.80".into(),
            enabled: true,
            ..Rule::default()
        }];
        let text = nftables(&config);
        let both = "{ \"enp1s0\", \"beacon-tun\" }";
        for line in [
            format!("ether saddr @blocked oifname {both} reject"),
            format!("ether saddr @asleep oifname {both} reject"),
            format!("iifname \"br-lan\" oifname {both} ip saddr 192.168.1.80 drop"),
            format!("iifname {both} jump from_internet"),
            format!("iifname {both} counter name wan_dropped drop"),
        ] {
            assert!(text.contains(&line), "{line}");
        }
    }

    #[test]
    fn names_are_looked_up_through_the_server_when_asked() {
        let far = dnsmasq(&tunnelled(), Path::new("/r"), true);
        assert!(far.contains("server=127.0.0.1#5383\n") && !far.contains("server=9.9.9.9"));
        let all = all(&tunnelled(), Path::new("/r"));
        assert_eq!(all.dnsmasq, far);
        assert!(all.tunnel.unwrap().contains(TUNNEL_IFACE));
    }
}

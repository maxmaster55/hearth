//! The settings page: one section at a time, each a set of panels drawn
//! from the draft. Controls are bound to settings by path (see `form`).

use hearth_proto::net::{Band, ClientMsg, Probe, Record, Role, Route, WanMode};
use hearth_ui::{dom, fmt, sheet};
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement};

use crate::firewall::field;
use crate::{form, with, App};

/// Section id, label and icon, in the order they are listed.
pub(crate) const SECTIONS: [(&str, &str, &str); 12] = [
    ("home", "Home network", "network"),
    ("internet", "Internet", "globe"),
    ("wifi", "Wi-Fi", "wifi"),
    ("sharing", "Fair sharing", "gauge"),
    ("routes", "Routes", "cable"),
    ("dns", "DNS and blocking", "funnel"),
    ("vpn", "VPN", "lock"),
    ("name", "Name on the internet", "pencil"),
    ("diagnostics", "Diagnostics", "activity"),
    ("alerts", "Alerts", "triangle-alert"),
    ("backup", "Backup and versions", "server"),
    ("system", "Password and system", "settings"),
];

/// The section each group of the list starts at, and the group's name.
const GROUPS: [(&str, &str); 3] = [
    ("home", "Network"),
    ("dns", "Names and access"),
    ("diagnostics", "Beacon"),
];

/// The icon beside a panel's title.
fn panel_icon(title: &str) -> &'static str {
    match title {
        "Addresses" | "Reserved addresses" => "monitor-smartphone",
        "Guest Wi-Fi" => "users",
        "Local names" => "house",
        "Recent lookups" => "search",
        "Programs Beacon uses" => "package",
        "Backup" => "archive",
        "What Beacon writes" => "file-code",
        "Earlier versions" => "rotate-cw",
        "Password" => "lock",
        "About" => "info",
        _ => SECTIONS
            .iter()
            .find(|(_, label, _)| *label == title)
            .map_or("settings", |(.., icon)| icon),
    }
}

fn panel(title: &str, tag: &str, body: &str) -> String {
    let tag = if tag.is_empty() {
        String::new()
    } else {
        format!(r#"<span class="tag">{}</span>"#, dom::esc(tag))
    };
    format!(
        r#"<section class="panel" aria-label="{0}"><div class="panel-head"><h2 class="with-icon"><span class="icon" aria-hidden="true">{1}</span>{0}</h2>{tag}</div>{body}</section>"#,
        dom::esc(title),
        dom::icon(panel_icon(title))
    )
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, l)| (v.to_string(), l.to_string()))
        .collect()
}

fn para(text: &str) -> String {
    format!("<p>{}</p>", dom::esc(text))
}

fn button(label: &str, attrs: &str) -> String {
    format!(
        r#"<button class="more" type="button" {attrs}>{}</button>"#,
        dom::esc(label)
    )
}

/// On a phone the list of sections is one row: brings the open one into sight.
pub(crate) fn reveal_section() {
    let list = dom::id("subnav");
    let open = list.query_selector("[aria-current]").ok().flatten();
    if let Some(link) = open.and_then(|link| link.dyn_into::<HtmlElement>().ok()) {
        list.set_scroll_left(link.offset_left() - 24);
    }
}

impl App {
    pub(crate) fn render_settings_page(&mut self) {
        let current = if SECTIONS.iter().any(|(id, ..)| *id == self.arg) {
            self.arg.clone()
        } else {
            "home".to_owned()
        };
        let nav: String = SECTIONS
            .iter()
            .map(|(id, label, icon)| {
                let group = GROUPS
                    .iter()
                    .find(|(first, _)| first == id)
                    .map(|(_, name)| format!(r#"<span class="sub-head">{name}</span>"#))
                    .unwrap_or_default();
                format!(
                    r##"{group}<a class="sub-link" href="#settings/{id}"{}>{}{label}</a>"##,
                    if *id == current {
                        r#" aria-current="page""#
                    } else {
                        ""
                    },
                    dom::icon(icon)
                )
            })
            .collect();
        dom::set_html("subnav", nav);
        let body = match current.as_str() {
            "internet" => self.section_internet(),
            "wifi" => self.section_wifi(),
            "dns" => self.section_dns(),
            "vpn" => self.section_vpn(),
            "sharing" => self.section_sharing(),
            "name" => self.section_name(),
            "routes" => self.section_routes(),
            "diagnostics" => self.section_diagnostics(),
            "alerts" => self.section_alerts(),
            "backup" => self.section_backup(),
            "system" => self.section_system(),
            _ => self.section_home(),
        };
        // Redrawing replaces the controls. Whoever is typing in one keeps
        // their place and what they have typed so far.
        let value_of = |element: &Element| {
            js_sys::Reflect::get(element, &"value".into())
                .ok()
                .and_then(|value| value.as_string())
        };
        let host = dom::id("settings-body");
        let typing = dom::doc()
            .active_element()
            .filter(|element| host.contains(Some(element)))
            .and_then(|element| {
                let key = ["data-path", "id"].iter().find_map(|name| {
                    let value = element.get_attribute(name).filter(|v| !v.is_empty())?;
                    Some(format!(r#"[{name}="{value}"]"#))
                })?;
                Some((key, value_of(&element)))
            });
        dom::set_html("settings-body", body);
        if let Some((selector, typed)) = typing {
            if let Ok(Some(element)) = host.query_selector(&selector) {
                if let (Some(typed), true) = (typed, element.tag_name() == "INPUT") {
                    let _ = js_sys::Reflect::set(&element, &"value".into(), &typed.into());
                }
                if let Ok(element) = element.dyn_into::<HtmlElement>() {
                    let _ = element.focus();
                }
            }
        }
    }

    /// Ports that could carry the internet or the home network.
    fn wired_ports(&self) -> Vec<(String, String)> {
        self.snap
            .links
            .iter()
            .filter(|link| !link.wireless && !matches!(link.role, Role::Vpn | Role::Guest))
            .filter(|link| {
                !link.name.starts_with("br-")
                    && !link.name.starts_with("docker")
                    && !link.name.starts_with("veth")
            })
            .map(|link| {
                let state = match (link.up, link.speed_mbit) {
                    (true, Some(speed)) if speed >= 1000 => {
                        format!("{} Gb/s, cable in", speed / 1000)
                    }
                    (true, Some(speed)) => format!("{speed} Mb/s, cable in"),
                    (true, None) => "cable in".to_owned(),
                    (false, _) => "no cable".to_owned(),
                };
                (link.name.clone(), format!("{} ({state})", link.name))
            })
            .collect()
    }

    fn section_internet(&self) -> String {
        let wan = &self.draft.wan;
        let internet = &self.snap.internet;
        let tag = if internet.up {
            format!("Connected · {}", internet.address)
        } else if wan.iface.is_empty() {
            "Not set up".to_owned()
        } else {
            "Not connected".to_owned()
        };
        let mut ports = vec![(String::new(), "Not chosen".to_owned())];
        ports.extend(self.wired_ports());
        let mut body = para("How this box reaches your provider.");
        body.push_str(&form::choice(
            "Connection type",
            "wan.mode",
            &form::word(&wan.mode),
            &[
                ("dhcp", "Automatic (DHCP)"),
                ("static", "Fixed address"),
                ("pppoe", "PPPoE login"),
            ],
        ));
        body.push_str(r#"<div class="form wide">"#);
        body.push_str(&form::select(
            "Network port",
            "wan.iface",
            "",
            &wan.iface,
            &ports,
        ));
        body.push_str(&form::number(
            "Packet size (MTU)",
            "wan.mtu",
            wan.mtu.into(),
        ));
        body.push_str(&form::text(
            "Hardware address to show the provider",
            "wan.mac",
            &wan.mac,
            r#"placeholder="The port's own""#,
        ));
        body.push_str("</div>");
        match wan.mode {
            WanMode::Dhcp => {}
            WanMode::Static => {
                body.push_str(r#"<div class="form wide">"#);
                body.push_str(&form::text(
                    "Address and size",
                    "wan.address",
                    &wan.address,
                    r#"placeholder="203.0.113.7/24""#,
                ));
                body.push_str(&form::text(
                    "Gateway",
                    "wan.gateway",
                    &wan.gateway,
                    r#"placeholder="203.0.113.1""#,
                ));
                body.push_str("</div>");
            }
            WanMode::Pppoe => {
                body.push_str(r#"<div class="form wide">"#);
                body.push_str(&form::text(
                    "User name from your provider",
                    "wan.username",
                    &wan.username,
                    "",
                ));
                body.push_str(&form::password("Password", "wan.password", &wan.password));
                body.push_str("</div>");
            }
        }
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "IPv6",
            "Ask the provider for an IPv6 prefix and share it with the house.",
            "wan.ipv6",
            wan.ipv6,
        ));
        body.push_str(&form::toggle(
            "Answer pings from the internet",
            "Useful for monitoring from outside. Off, the router stays silent.",
            "wan.ping",
            wan.ping,
        ));
        body.push_str("</div>");
        panel("Internet", &tag, &body)
    }

    fn section_home(&self) -> String {
        let (lan, dhcp) = (&self.draft.lan, &self.draft.dhcp);
        let available: Vec<String> = self
            .wired_ports()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let mut body = String::from(r#"<div class="form wide">"#);
        body.push_str(&form::text(
            "Router address",
            "lan.address",
            &lan.address,
            "",
        ));
        body.push_str(&form::select(
            "Network size",
            "lan.prefix",
            "int",
            &lan.prefix.to_string(),
            &pairs(&[
                ("24", "/24 (254 devices)"),
                ("23", "/23 (510 devices)"),
                ("22", "/22 (1,022 devices)"),
                ("16", "/16 (65,534 devices)"),
            ]),
        ));
        body.push_str(&form::text(
            "Local name ending",
            "lan.domain",
            &lan.domain,
            "",
        ));
        body.push_str("</div>");
        body.push_str(&form::list(
            "Wired ports for the house",
            &if available.is_empty() {
                "Separate several with commas.".to_owned()
            } else {
                format!(
                    "Separate several with commas. This machine has: {}.",
                    available.join(", ")
                )
            },
            "lan.ifaces",
            &lan.ifaces,
        ));
        let mut out = panel("Home network", "", &body);

        let handed = self.snap.devices.iter().filter(|d| d.online).count();
        let mut body = String::from("<div>");
        body.push_str(&form::toggle(
            "Hand out addresses (DHCP)",
            "Switch off only if another box on the network does this.",
            "dhcp.enabled",
            dhcp.enabled,
        ));
        body.push_str(r#"</div><div class="form wide">"#);
        body.push_str(&form::text("From", "dhcp.start", &dhcp.start, ""));
        body.push_str(&form::text("To", "dhcp.end", &dhcp.end, ""));
        body.push_str(&form::select(
            "Keep each one for",
            "dhcp.lease_hours",
            "int",
            &dhcp.lease_hours.to_string(),
            &pairs(&[
                ("1", "1 hour"),
                ("12", "12 hours"),
                ("24", "1 day"),
                ("168", "1 week"),
            ]),
        ));
        body.push_str("</div>");
        out.push_str(&panel("Addresses", &format!("{handed} in use"), &body));

        let reserved: String = self
            .draft
            .devices
            .iter()
            .filter(|rule| !rule.fixed_ip.is_empty())
            .map(|rule| {
                let name = self.device(&rule.mac).map_or(rule.mac.as_str(), |d| d.name.as_str());
                format!(
                    r##"<a class="item" href="#device/{}"><span class="grow"><b>{}</b><span class="sub">{}</span></span><span class="tag">{}</span></a>"##,
                    rule.mac,
                    dom::esc(name),
                    rule.mac,
                    rule.fixed_ip
                )
            })
            .collect();
        let body = if reserved.is_empty() {
            para("No device has a reserved address. Open a device and switch on \"Always the same address\".")
        } else {
            format!(r#"<div class="list">{reserved}</div>"#)
        };
        out.push_str(&panel("Reserved addresses", "", &body));
        out
    }

    fn section_wifi(&self) -> String {
        let wifi = &self.draft.wifi;
        let cards: Vec<(String, String)> = self
            .snap
            .links
            .iter()
            .filter(|link| link.wireless)
            .map(|link| (link.name.clone(), link.name.clone()))
            .collect();
        let mut body = String::new();
        if cards.is_empty() {
            body.push_str(&para("This machine has no wireless card that Beacon can see. Wi-Fi needs one that can act as an access point."));
        }
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "Wi-Fi",
            "Run an access point on this machine's wireless card.",
            "wifi.enabled",
            wifi.enabled,
        ));
        body.push_str(r#"</div><div class="form wide">"#);
        let mut choices = vec![(String::new(), "Not chosen".to_owned())];
        choices.extend(cards);
        body.push_str(&form::select(
            "Wireless card",
            "wifi.iface",
            "",
            &wifi.iface,
            &choices,
        ));
        body.push_str(&form::text("Network name", "wifi.ssid", &wifi.ssid, ""));
        body.push_str(&form::password("Password", "wifi.password", &wifi.password));
        body.push_str(r#"</div><div class="form wide">"#);
        body.push_str(&form::select(
            "Security",
            "wifi.security",
            "",
            &form::word(&wifi.security),
            &pairs(&[
                ("mixed", "WPA3, with WPA2 for older devices"),
                ("wpa3", "WPA3 only"),
                ("wpa2", "WPA2"),
            ]),
        ));
        body.push_str(&form::text(
            "Country (two letters)",
            "wifi.country",
            &wifi.country,
            r#"placeholder="DE" maxlength="2""#,
        ));
        body.push_str(r#"</div><div class="form wide">"#);
        body.push_str(&form::select(
            "Band",
            "wifi.band",
            "",
            &form::word(&wifi.band),
            &pairs(&[
                ("g5", "5 GHz (faster)"),
                ("g2", "2.4 GHz (reaches further)"),
            ]),
        ));
        let channels: Vec<(String, String)> = match wifi.band {
            Band::G2 => (1..=13u16)
                .map(|c| (c.to_string(), c.to_string()))
                .collect(),
            Band::G5 => [36u16, 40, 44, 48, 149, 153, 157, 161]
                .iter()
                .map(|c| (c.to_string(), c.to_string()))
                .collect(),
        };
        body.push_str(&form::select(
            "Channel",
            "wifi.channel",
            "int",
            &wifi.channel.to_string(),
            &channels,
        ));
        let widths: &[(&str, &str)] = match wifi.band {
            Band::G2 => &[("20", "20 MHz"), ("40", "40 MHz")],
            Band::G5 => &[("20", "20 MHz"), ("40", "40 MHz"), ("80", "80 MHz")],
        };
        body.push_str(&form::select(
            "Width",
            "wifi.width",
            "int",
            &wifi.width.to_string(),
            &pairs(widths),
        ));
        body.push_str("</div><div>");
        body.push_str(&form::toggle(
            "Hide the network name",
            "Devices must type the name to join.",
            "wifi.hidden",
            wifi.hidden,
        ));
        body.push_str("</div>");
        let clients = self
            .snap
            .devices
            .iter()
            .filter(|d| {
                d.online
                    && matches!(
                        d.medium,
                        hearth_proto::net::Medium::Wifi2 | hearth_proto::net::Medium::Wifi5
                    )
            })
            .count();
        let mut out = panel("Wi-Fi", &fmt::plural(clients, "client"), &body);

        let guest = &wifi.guest;
        let mut body = String::from("<div>");
        body.push_str(&form::toggle(
            "Guest network",
            "A second name whose devices reach the internet only, and not each other.",
            "wifi.guest.enabled",
            guest.enabled,
        ));
        body.push_str(r#"</div><div class="form wide">"#);
        body.push_str(&form::text(
            "Network name",
            "wifi.guest.ssid",
            &guest.ssid,
            "",
        ));
        body.push_str(&form::password(
            "Password",
            "wifi.guest.password",
            &guest.password,
        ));
        body.push_str(&form::text(
            "Router address for guests",
            "wifi.guest.address",
            &guest.address,
            "",
        ));
        body.push_str("</div>");
        out.push_str(&panel("Guest Wi-Fi", "", &body));
        out
    }

    fn section_dns(&self) -> String {
        let dns = &self.draft.dns;
        let stats = &self.snap.dns;
        let mut body = form::list(
            "Look names up at",
            "Addresses, such as 9.9.9.9 (Quad9), 1.1.1.1 (Cloudflare) or 8.8.8.8 (Google).",
            "dns.upstream",
            &dns.upstream,
        );
        let lists = if stats.listed == 0 {
            "The lists are fetched once this is applied.".to_owned()
        } else if stats.lists_updated == 0 {
            format!("{} names on the lists.", fmt::count(stats.listed))
        } else {
            format!(
                "{} names on the lists, fetched {}.",
                fmt::count(stats.listed),
                fmt::day_time(stats.lists_updated)
            )
        };
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "Block ads and trackers",
            &lists,
            "dns.block_ads",
            dns.block_ads,
        ));
        body.push_str(&form::toggle(
            "Block adult sites",
            "For every device on the network.",
            "dns.block_adult",
            dns.block_adult,
        ));
        body.push_str("</div>");
        body.push_str(&form::list(
            "More blocklists",
            "Web addresses of hosts files.",
            "dns.lists",
            &dns.lists,
        ));
        body.push_str(r#"<div class="form wide">"#);
        body.push_str(&form::list(
            "Never block",
            "Names the lists get wrong.",
            "dns.allow",
            &dns.allow,
        ));
        body.push_str(&form::list(
            "Always block",
            "Names of your own choosing.",
            "dns.deny",
            &dns.deny,
        ));
        body.push_str("</div>");
        body.push_str(&format!(
            r#"<div class="actions">{}</div>"#,
            button("Fetch the lists now", r#"data-act="update-lists""#)
        ));
        let mut out = panel(
            "DNS and blocking",
            &format!("{} lookups today", fmt::count(stats.queries)),
            &body,
        );

        let rows: String = dns
            .records
            .iter()
            .enumerate()
            .map(|(index, record)| {
                format!(
                    r#"<div class="item"><span class="grow"><b class="mono">{}</b><span class="sub">{}</span></span>{}</div>"#,
                    dom::esc(&record.name),
                    dom::esc(&record.ip),
                    button("Remove", &format!(r#"data-act="remove-record" data-index="{index}""#))
                )
            })
            .collect();
        let mut body = para(&format!(
            "Names of your own that answer with an address at home. The router itself is always router.{}.",
            self.draft.lan.domain
        ));
        body.push_str(&format!(r#"<div class="list">{rows}</div>"#));
        body.push_str(&format!(
            r#"<div class="actions">{}</div>"#,
            button("Add a name", r#"data-act="add-record""#)
        ));
        out.push_str(&panel("Local names", "", &body));

        let rows: String = self
            .lookups
            .iter()
            .take(40)
            .map(|lookup| {
                format!(
                    r#"<div class="item"><span class="grow"><b class="mono">{}</b><span class="sub">{} · {}</span></span>{}</div>"#,
                    dom::esc(&lookup.name),
                    dom::esc(&lookup.client),
                    fmt::clock(lookup.time),
                    if lookup.blocked { r#"<span class="tag bad">Blocked</span>"# } else { "" }
                )
            })
            .collect();
        let body = if rows.is_empty() {
            para("No lookups yet.")
        } else {
            format!(r#"<div class="list">{rows}</div>"#)
        };
        let body = format!(
            r#"{body}<div class="actions">{}</div>"#,
            button("Refresh", r#"data-act="lookups""#)
        );
        out.push_str(&panel("Recent lookups", "", &body));
        out
    }

    fn section_vpn(&self) -> String {
        let vpn = &self.draft.vpn;
        let now = (js_sys::Date::now() / 1000.0) as u64;
        let mut body = para("WireGuard brings your own devices home from anywhere. Adding one shows a QR code to scan.");
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "VPN",
            "Listen for your devices on the internet side.",
            "vpn.enabled",
            vpn.enabled,
        ));
        body.push_str(r#"</div><div class="form wide">"#);
        body.push_str(&form::number("Port", "vpn.port", vpn.port.into()));
        body.push_str(&form::text(
            "Router address inside the VPN",
            "vpn.address",
            &vpn.address,
            "",
        ));
        body.push_str(&form::text(
            "Address devices dial",
            "vpn.endpoint",
            &vpn.endpoint,
            r#"placeholder="Your name on the internet""#,
        ));
        body.push_str("</div>");
        let mut rows = String::new();
        for (index, peer) in vpn.peers.iter().enumerate() {
            let status = self.snap.peers.iter().find(|p| p.id == peer.id);
            let connected = status.is_some_and(|p| now.saturating_sub(p.last_seen) < 180);
            let about = match status {
                Some(p) if connected => format!(
                    "{} · connected from {} · {} today",
                    peer.address,
                    p.endpoint,
                    fmt::size(p.today)
                ),
                Some(p) if p.last_seen > 0 => format!(
                    "{} · last connected {}",
                    peer.address,
                    fmt::day_time(p.last_seen)
                ),
                _ => format!("{} · has not connected yet", peer.address),
            };
            rows.push_str(&format!(
                r#"<div class="item"><span class="dot{}"></span><span class="grow"><b>{}</b><span class="sub">{}</span></span>{}{}</div>"#,
                if connected { "" } else { " off" },
                dom::esc(&peer.name),
                dom::esc(&about),
                button("Remove", &format!(r#"data-act="remove-peer" data-id="{}""#, peer.id)),
                form::switch(&format!("{} may connect", peer.name), peer.enabled, &format!(r#"data-toggle="vpn.peers.{index}.enabled""#)),
            ));
        }
        body.push_str(&format!(r#"<div class="list">{rows}</div>"#));
        body.push_str(&format!(
            r#"<div class="actions"><button class="primary small" type="button" data-act="add-peer">{}Add a device</button>{}</div>"#,
            dom::icon("plus"),
            button("See the WireGuard file", r#"data-act="show-file" data-file="wireguard" data-draft="true""#)
        ));
        let connected = self
            .snap
            .peers
            .iter()
            .filter(|p| now.saturating_sub(p.last_seen) < 180)
            .count();
        panel(
            "VPN",
            &format!("{connected} of {} connected", vpn.peers.len()),
            &body,
        )
    }

    fn section_sharing(&self) -> String {
        let qos = &self.draft.qos;
        let mut body = para("When the line is full, one big download can make everything else stutter. With your line's real speeds, Beacon queues traffic itself and shares it fairly, so calls and games stay smooth.");
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "Fair sharing",
            "Costs a few percent of top speed.",
            "qos.enabled",
            qos.enabled,
        ));
        body.push_str(r#"</div><div class="form wide">"#);
        body.push_str(&form::number(
            "Download speed of your line, Mb/s",
            "qos.down_mbit",
            qos.down_mbit.into(),
        ));
        body.push_str(&form::number(
            "Upload speed, Mb/s",
            "qos.up_mbit",
            qos.up_mbit.into(),
        ));
        body.push_str("</div>");
        body.push_str(&para(
            "Use what a speed test measures, not what the contract says.",
        ));
        panel("Fair sharing", "", &body)
    }

    fn section_name(&self) -> String {
        let ddns = &self.draft.ddns;
        let mut body = para("Home connections change address. A dynamic name follows it, so the VPN and your forwards keep working. Sign up with a provider such as DuckDNS and paste its update address here.");
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "Keep a name pointing here",
            "Beacon tells the provider whenever the address changes.",
            "ddns.enabled",
            ddns.enabled,
        ));
        body.push_str(r#"</div><div class="form">"#);
        body.push_str(&form::text(
            "Name",
            "ddns.hostname",
            &ddns.hostname,
            r#"placeholder="myhome.duckdns.org""#,
        ));
        body.push_str(&form::text(
            "Update address",
            "ddns.url",
            &ddns.url,
            r#"placeholder="https://www.duckdns.org/update?domains=myhome&amp;token=…&amp;ip={ip}""#,
        ));
        body.push_str("</div>");
        body.push_str(&para("Write {ip} where the address belongs. The update address holds your token: treat it like a password."));
        panel("Name on the internet", "", &body)
    }

    fn section_routes(&self) -> String {
        let rows: String = self
            .draft
            .routes
            .iter()
            .enumerate()
            .map(|(index, route)| {
                format!(
                    r#"<div class="item"><span class="grow"><b class="mono">{}</b><span class="sub">through {}</span></span>{}{}</div>"#,
                    dom::esc(&route.dest),
                    dom::esc(&route.via),
                    button("Remove", &format!(r#"data-act="remove-route" data-id="{}""#, route.id)),
                    form::switch(&format!("Route to {}", route.dest), route.enabled, &format!(r#"data-toggle="routes.{index}.enabled""#)),
                )
            })
            .collect();
        let mut body = para("Only needed when another router at home leads to a network of its own. Most homes have none.");
        body.push_str(&format!(r#"<div class="list">{rows}</div>"#));
        body.push_str(&format!(
            r#"<div class="actions">{}</div>"#,
            button("Add a route", r#"data-act="add-route""#)
        ));
        panel("Routes", "", &body)
    }

    fn section_diagnostics(&self) -> String {
        let mut body = para(
            "Check a connection from the router itself. The output appears at the bottom right.",
        );
        body.push_str(r#"<div class="form"><label class="field">Name or address<input id="diag-target" type="text" value="1.1.1.1" autocomplete="off" spellcheck="false"></label></div>"#);
        body.push_str(&format!(
            r#"<div class="actions">{}{}{}</div>"#,
            button("Ping", r#"data-act="diagnose" data-probe="ping""#),
            button(
                "Trace the route",
                r#"data-act="diagnose" data-probe="trace""#
            ),
            button(
                "Look up the name",
                r#"data-act="diagnose" data-probe="lookup""#
            ),
        ));
        let mut out = panel("Diagnostics", "", &body);

        let rows: String = self
            .tools
            .iter()
            .map(|tool| {
                format!(
                    r#"<div class="item"><span class="dot{}"></span><span class="grow"><b class="mono">{}</b><span class="sub">For {}</span></span><span class="tag{}">{}</span></div>"#,
                    if tool.found { "" } else { " off" },
                    dom::esc(&tool.name),
                    dom::esc(&tool.needed_for),
                    if tool.found { "" } else { " bad" },
                    if tool.found { "Installed" } else { "Missing" }
                )
            })
            .collect();
        let body = format!(
            r#"{}<div class="list">{rows}</div>"#,
            para("Beacon drives these programs. A missing one switches off what depends on it.")
        );
        out.push_str(&panel("Programs Beacon uses", "", &body));
        out
    }

    fn section_alerts(&self) -> String {
        let body = format!(
            r#"<p>Beacon can push alerts to your phone through <a href="https://ntfy.sh" target="_blank" rel="noopener">ntfy</a> or any webhook: the internet going down, a device you have not seen before.</p><div class="form"><label class="field">Address<input id="notify-url" type="url" value="{}" placeholder="https://ntfy.sh/your-topic" autocomplete="off"></label></div><div class="actions"><button class="primary small" type="button" data-act="notify-save">Save</button>{}</div>"#,
            dom::esc(&self.notify_url),
            button("Send a test", r#"data-act="notify-test""#)
        );
        panel("Alerts", "", &body)
    }

    fn section_backup(&self) -> String {
        let mut body = para("A copy holds every setting, including the VPN's key and your passwords. Keep it somewhere safe.");
        body.push_str(&format!(
            r#"<div class="actions">{}{}</div>"#,
            button(
                "Show a copy of the settings",
                r#"data-act="show-file" data-file="export" data-draft="true""#
            ),
            button("Load a copy", r#"data-act="import""#)
        ));
        let mut out = panel("Backup", "", &body);

        let file = |label: &str, kind: &str| {
            button(
                label,
                &format!(r#"data-act="show-file" data-file="{kind}" data-draft="true""#),
            )
        };
        let body = format!(
            r#"{}<div class="actions">{}{}{}{}{}</div>"#,
            para("Nothing is hidden: these are the files your settings turn into, including changes not applied yet."),
            file("Firewall (nftables)", "nftables"),
            file("Addresses and DNS (dnsmasq)", "dnsmasq"),
            file("Wi-Fi (hostapd)", "hostapd"),
            file("Network ports (systemd-networkd)", "networkd"),
            file("VPN (WireGuard)", "wireguard"),
        );
        out.push_str(&panel("What Beacon writes", "", &body));

        let rows: String = self
            .revisions
            .iter()
            .map(|revision| {
                format!(
                    r#"<div class="item"><span class="grow"><b>{}</b><span class="sub">{}</span></span>{}</div>"#,
                    fmt::day_time(revision.time),
                    dom::esc(if revision.note.is_empty() { "No description" } else { &revision.note }),
                    button("Load", &format!(r#"data-act="restore" data-id="{}""#, revision.id))
                )
            })
            .collect();
        let body = if rows.is_empty() {
            para("Every time you keep a change, the settings are saved here. Nothing has been kept yet.")
        } else {
            format!(
                r#"{}<div class="list">{rows}</div>"#,
                para("Each time you kept a change. Loading one makes it the draft; nothing changes until you apply.")
            )
        };
        out.push_str(&panel("Earlier versions", "", &body));
        out
    }

    fn section_system(&self) -> String {
        let body = r#"<div class="form"><label class="field">Current password<input id="password-current" type="password" autocomplete="current-password"></label><label class="field">New password<input id="password-new" type="password" autocomplete="new-password"></label><p class="form-note" id="password-note" role="status" hidden></p></div><div class="actions"><button class="primary small" type="button" data-act="password">Change password</button></div>"#;
        let mut out = panel("Password", "", body);
        let about = if self.demo {
            "This is a simulated network. Settings are checked and saved, but nothing real is changed."
        } else {
            "Beacon changes this machine through systemd-networkd, nftables, dnsmasq and hostapd. Removing Beacon and restarting gives the machine back as it was."
        };
        out.push_str(&panel("About", "", &para(about)));
        out
    }

    /// Asks for what a connection type needs before switching to it. False
    /// if this one needs nothing more than is already there.
    pub(crate) fn ask_connection(&mut self, mode: &str) -> bool {
        let wan = &self.draft.wan;
        let input = |label: &str, id: &str, value: &str, extra: &str| {
            format!(
                r#"<label class="field">{label}<input id="{id}" type="text" value="{}" autocomplete="off" spellcheck="false" required {extra}></label>"#,
                dom::esc(value)
            )
        };
        match mode {
            "static" if wan.address.is_empty() || wan.gateway.is_empty() => {
                let body = format!(
                    r#"<p>Your provider gave you these. The size is the number after the slash.</p><div class="form">{}{}</div>"#,
                    input(
                        "Address and size",
                        "conn-address",
                        &wan.address,
                        r#"placeholder="203.0.113.7/24""#
                    ),
                    input(
                        "Gateway",
                        "conn-gateway",
                        &wan.gateway,
                        r#"placeholder="203.0.113.1""#
                    ),
                );
                sheet::ask("Fixed address", &body, "Use it", false, || {
                    let (address, gateway) = (field("conn-address"), field("conn-gateway"));
                    with(|app| {
                        app.edit(|draft| {
                            draft.wan.mode = WanMode::Static;
                            draft.wan.address = address;
                            draft.wan.gateway = gateway;
                        })
                    });
                });
                true
            }
            "pppoe" if wan.username.is_empty() || wan.password.is_empty() => {
                let body = format!(
                    r#"<p>The login your provider gave you for the line.</p><div class="form">{}<label class="field">Password<input id="conn-password" type="password" autocomplete="off" required></label></div>"#,
                    input("User name", "conn-username", &wan.username, ""),
                );
                sheet::ask("PPPoE login", &body, "Use it", false, || {
                    let (username, password) =
                        (field("conn-username"), dom::input("conn-password").value());
                    with(|app| {
                        app.edit(|draft| {
                            draft.wan.mode = WanMode::Pppoe;
                            draft.wan.username = username;
                            draft.wan.password = password;
                        })
                    });
                });
                true
            }
            _ => false,
        }
    }

    /// Handles the settings pages' controls. False if `action` is not one.
    pub(crate) fn act_settings(&mut self, action: &str, element: &Element) -> bool {
        let id: u32 = element
            .get_attribute("data-id")
            .and_then(|id| id.parse().ok())
            .unwrap_or(0);
        let index: usize = element
            .get_attribute("data-index")
            .and_then(|i| i.parse().ok())
            .unwrap_or(usize::MAX);
        match action {
            "update-lists" => self.request(ClientMsg::UpdateLists),
            "lookups" => self.request(ClientMsg::Lookups),
            "add-record" => {
                let body = format!(
                    r#"<div class="form"><label class="field">Name<input id="rec-name" type="text" placeholder="nas.{}" autocomplete="off" spellcheck="false" required></label><label class="field">Address<input id="rec-ip" type="text" placeholder="192.168.1.10" autocomplete="off" required></label></div>"#,
                    dom::esc(&self.draft.lan.domain)
                );
                sheet::ask("Add a local name", &body, "Add", false, || {
                    let record = Record {
                        name: field("rec-name"),
                        ip: field("rec-ip"),
                    };
                    with(|app| app.edit(|draft| draft.dns.records.push(record)));
                });
            }
            "remove-record" => self.edit(|draft| {
                if index < draft.dns.records.len() {
                    draft.dns.records.remove(index);
                }
            }),
            "add-peer" => {
                sheet::ask_text("Add a device to the VPN", "Its name", "", "Add", |name| {
                    with(|app| app.request(ClientMsg::AddPeer { name }));
                });
            }
            "remove-peer" => self.edit(|draft| draft.vpn.peers.retain(|p| p.id != id)),
            "add-route" => {
                let body = r#"<div class="form"><label class="field">Network<input id="route-dest" type="text" placeholder="10.20.0.0/16" autocomplete="off" required></label><label class="field">Through<input id="route-via" type="text" placeholder="192.168.1.2" autocomplete="off" required></label></div>"#;
                sheet::ask("Add a route", body, "Add", false, || {
                    with(|app| {
                        let route = Route {
                            id: app.draft.next_id(),
                            dest: field("route-dest"),
                            via: field("route-via"),
                            enabled: true,
                        };
                        app.edit(|draft| draft.routes.push(route));
                    });
                });
            }
            "remove-route" => self.edit(|draft| draft.routes.retain(|r| r.id != id)),
            "diagnose" => {
                let probe = match element.get_attribute("data-probe").as_deref() {
                    Some("trace") => Probe::Trace,
                    Some("lookup") => Probe::Lookup,
                    _ => Probe::Ping,
                };
                self.request(ClientMsg::Diagnose {
                    probe,
                    target: field("diag-target"),
                });
            }
            "notify-save" => self.request(ClientMsg::SetNotify {
                url: field("notify-url"),
            }),
            "notify-test" => self.request(ClientMsg::TestNotify),
            "import" => {
                let body = r#"<p>Paste a copy made with "Show a copy of the settings". It becomes the draft; nothing changes until you apply.</p><label class="field">Settings<textarea id="import-json" spellcheck="false" required></textarea></label>"#;
                sheet::ask("Load a copy of the settings", body, "Load", false, || {
                    with(|app| {
                        app.request(ClientMsg::Import {
                            json: field("import-json"),
                        })
                    });
                });
            }
            "restore" => self.request(ClientMsg::Restore { id: id.into() }),
            "password" => hearth_ui::gate::change_password(),
            _ => return false,
        }
        true
    }
}

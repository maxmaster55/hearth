//! The settings page: one section at a time, each a set of panels drawn
//! from the draft. Controls are bound to settings by path (see `form`).

use hearth_proto::net::{
    Band, ClientMsg, Fallback, Probe, Record, Role, Route, TunnelKind, TunnelState, TunnelUse,
    WanMode,
};
use hearth_ui::{dom, fmt, sheet};
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement};

use crate::devices::{blob_of, icon_for};
use crate::firewall::field;
use crate::{form, with, App};

/// Section id, label and icon, in the order they are listed.
pub(crate) const SECTIONS: [(&str, &str, &str); 13] = [
    ("home", "Home network", "network"),
    ("internet", "Internet", "globe"),
    ("server", "Remote server", "waypoints"),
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
        "Server details" => "server",
        "Who goes through it" => "users",
        "If the server stops answering" => "shield",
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

/// A text box on its own line, with a word about it below.
fn hinted(label: &str, path: &str, value: &str, hint: &str) -> String {
    format!(
        r#"<label class="field">{}<input type="text" data-path="{path}" value="{}" autocomplete="off" spellcheck="false"><small>{}</small></label>"#,
        dom::esc(label),
        dom::esc(value),
        dom::esc(hint)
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
            "server" => self.section_server(),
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

    fn section_server(&self) -> String {
        let tunnel = &self.draft.tunnel;
        // What is true now is about the settings in use, not the draft.
        let using = &self.staged.applied.tunnel;
        let status = &self.snap.tunnel;
        let tag = match status.state {
            TunnelState::Off => "Off".to_owned(),
            TunnelState::Connecting => "Connecting".to_owned(),
            TunnelState::Up => match status.latency_ms {
                Some(ms) => format!("Connected · {ms:.0} ms"),
                None => "Connected".to_owned(),
            },
            TunnelState::Down => "Not answering".to_owned(),
        };

        let mut body = para("Sends your home's traffic through a server you rent somewhere else. Websites see that server's address instead of yours, and your provider sees one encrypted connection.");
        body.push_str("<div>");
        body.push_str(&form::row(
            "Use the remote server",
            "Off means everything goes out the normal way.",
            &form::switch(
                "Use the remote server",
                tunnel.enabled,
                r#"data-act="server-use""#,
            ),
        ));
        body.push_str("</div>");
        let shown = match tunnel.kind {
            TunnelKind::Ssh => "An SSH connection",
            _ if !tunnel.sni.is_empty() => &tunnel.sni,
            _ if !tunnel.host.is_empty() => &tunnel.host,
            _ => "Not set",
        };
        let chosen = self.draft.devices.iter().filter(|r| r.tunnel).count();
        let who = match (tunnel.who, chosen) {
            (TunnelUse::Everyone, _) => "Every device".to_owned(),
            (TunnelUse::Chosen, 1) => "1 device".to_owned(),
            (TunnelUse::Chosen, n) => format!("{n} devices"),
        };
        let arrow = format!("<i>{}</i>", dom::icon("arrow-right"));
        let step = |what: &str, value: &str| {
            format!("<div><dt>{what}</dt><dd>{}</dd></div>", dom::esc(value))
        };
        body.push_str(&format!(
            r#"<dl class="way" aria-label="The way your traffic goes">{}{arrow}{}{arrow}{}</dl>"#,
            step("Home", &who),
            step("Your provider sees", shown),
            step(
                "Websites see",
                if tunnel.host.is_empty() {
                    "Not set"
                } else {
                    &tunnel.host
                }
            ),
        ));
        if status.state == TunnelState::Down {
            let (class, text) = match using.fallback {
                Fallback::Block => (" critical", "The server is not answering, so the devices that use it have no internet. Beacon keeps trying."),
                Fallback::Direct => ("", "The server is not answering, so traffic goes out the normal way and your own address shows. Beacon keeps trying."),
            };
            body.push_str(&format!(
                r#"<div class="alerts"><div class="alert{class}">{}<span class="grow">{text}</span></div></div>"#,
                dom::icon("triangle-alert")
            ));
        }
        body.push_str(&format!(
            r#"<div class="actions">{}{}</div>"#,
            button("Test the connection", r#"data-act="server-test""#),
            button(
                "See the sing-box file",
                r#"data-act="show-file" data-file="tunnel" data-draft="true""#
            )
        ));
        let mut out = panel("Remote server", &tag, &body);

        let mut body = format!(
            r#"<div class="actions"><button class="primary small" type="button" data-act="server-link">{}Paste a link</button>{}</div>"#,
            dom::icon("link"),
            button("Set up a new server", r#"data-act="server-setup""#)
        );
        body.push_str(&para(
            "Paste the link your server gave you, or fill it in by hand.",
        ));
        let kinds: String = [
            ("reality", "REALITY"),
            ("websocket", "WebSocket"),
            ("trojan", "Trojan"),
            ("ssh", "SSH"),
        ]
        .iter()
        .map(|(value, text)| {
            format!(
                r#"<button class="filter" type="button" data-act="server-kind" data-value="{value}" aria-pressed="{}">{text}</button>"#,
                form::word(&tunnel.kind) == *value
            )
        })
        .collect();
        body.push_str(&format!(
            r#"<div class="filters" role="group" aria-label="Kind of tunnel">{kinds}</div>"#
        ));
        body.push_str(&para(match tunnel.kind {
            TunnelKind::Reality => "Best for masking. It looks like a visit to a real website, needs no domain of your own, and Beacon still checks that it is your server.",
            TunnelKind::Websocket => "Looks like a website with live updates, and works behind a CDN. The server needs a domain and a certificate.",
            TunnelKind::Trojan => "Ordinary HTTPS with a password. The server needs a domain and a certificate.",
            TunnelKind::Ssh => "Works with any Linux server as it is. It is encrypted but easy to recognise as SSH, and carries no UDP: some calls and games will not work.",
        }));
        body.push_str(r#"<div class="form wide">"#);
        body.push_str(&form::text(
            "Name",
            "tunnel.name",
            &tunnel.name,
            r#"placeholder="Dubai""#,
        ));
        body.push_str(&form::text(
            "Server address",
            "tunnel.host",
            &tunnel.host,
            r#"placeholder="203.0.113.24""#,
        ));
        body.push_str(&form::number("Port", "tunnel.port", tunnel.port.into()));
        body.push_str("</div>");
        if tunnel.kind != TunnelKind::Ssh {
            body.push_str(&hinted(
                "Site name to show (SNI)",
                "tunnel.sni",
                &tunnel.sni,
                if tunnel.kind == TunnelKind::Reality {
                    "What anyone watching the line sees. It must be the one your server was set up with."
                } else {
                    "What anyone watching the line sees. The server's certificate must be for this name. Empty: the server's address."
                },
            ));
        }
        body.push_str(r#"<div class="form wide">"#);
        match tunnel.kind {
            TunnelKind::Reality => {
                body.push_str(&form::password("User ID", "tunnel.id", &tunnel.id));
                body.push_str(&form::text(
                    "Server's public key",
                    "tunnel.public_key",
                    &tunnel.public_key,
                    "",
                ));
                body.push_str(&form::text(
                    "Short ID",
                    "tunnel.short_id",
                    &tunnel.short_id,
                    "",
                ));
            }
            TunnelKind::Websocket => {
                body.push_str(&form::password("User ID", "tunnel.id", &tunnel.id));
                body.push_str(&form::text("Path", "tunnel.path", &tunnel.path, ""));
                body.push_str(&form::text(
                    "Host header",
                    "tunnel.host_header",
                    &tunnel.host_header,
                    r#"placeholder="The same as the site name""#,
                ));
            }
            TunnelKind::Trojan => body.push_str(&form::password(
                "Password",
                "tunnel.password",
                &tunnel.password,
            )),
            TunnelKind::Ssh => {
                body.push_str(&form::text("User name", "tunnel.user", &tunnel.user, ""));
                body.push_str(&form::password(
                    "Password",
                    "tunnel.password",
                    &tunnel.password,
                ));
            }
        }
        body.push_str("</div>");
        if tunnel.kind == TunnelKind::Reality {
            body.push_str("<div>");
            body.push_str(&form::toggle(
                "Vision",
                "Hides the pattern of a secure connection inside another. The server must have it on too.",
                "tunnel.vision",
                tunnel.vision,
            ));
            body.push_str("</div>");
        }
        if tunnel.kind == TunnelKind::Ssh {
            body.push_str(&hinted(
                "Server's host key",
                "tunnel.host_key",
                &tunnel.host_key,
                "Proves it is your server. The command ssh-keyscan and its address shows it.",
            ));
            body.push_str("<div>");
            let (about, label) = if tunnel.private_key.is_empty() {
                ("None. The password is used.", "Add a key")
            } else {
                ("One is stored, and is used instead of the password.", "Change")
            };
            body.push_str(&form::row(
                "Private key",
                about,
                &button(label, r#"data-act="server-key""#),
            ));
            body.push_str("</div>");
        }
        out.push_str(&panel("Server details", "", &body));

        let mut body = form::choice(
            "Who goes through it",
            "tunnel.who",
            &form::word(&tunnel.who),
            &[("everyone", "Everyone"), ("chosen", "Only devices I choose")],
        );
        if tunnel.who == TunnelUse::Chosen {
            let rows: String = self
                .snap
                .devices
                .iter()
                .map(|device| {
                    let on = self.draft.rule_for(&device.mac).is_some_and(|r| r.tunnel);
                    format!(
                        r#"<div class="item"><span class="{}">{}</span><span class="grow"><b>{}</b><span class="sub">{}</span></span>{}</div>"#,
                        blob_of(&device.mac, on),
                        dom::icon(icon_for(&device.kind)),
                        dom::esc(&device.name),
                        dom::esc(&device.ip),
                        form::switch(
                            &format!("{} uses the remote server", device.name),
                            on,
                            &format!(
                                r#"data-act="server-device" data-mac="{}""#,
                                dom::esc(&device.mac)
                            )
                        )
                    )
                })
                .collect();
            body.push_str(&if rows.is_empty() {
                para("No devices have been seen yet. They appear here as they join the network.")
            } else {
                format!(r#"<div class="list">{rows}</div>"#)
            });
            body.push_str(&para("A device is known by its hardware address. A phone that uses a private address for your Wi-Fi keeps its place here only while that address stays the same."));
        }
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "Guest Wi-Fi too",
            "Guests use the normal way out unless this is on.",
            "tunnel.guests",
            tunnel.guests,
        ));
        body.push_str("</div>");
        out.push_str(&panel("Who goes through it", "", &body));

        let mut body = form::choice(
            "If the server stops answering",
            "tunnel.fallback",
            &form::word(&tunnel.fallback),
            &[
                ("block", "Stop the internet"),
                ("direct", "Use the normal way out"),
            ],
        );
        body.push_str(&para(match tunnel.fallback {
            Fallback::Block => "Nothing leaves with your own address. Devices wait until the server is back.",
            Fallback::Direct => "The internet keeps working, but websites and your provider see your traffic as usual until the server is back. A little can also slip out while the tunnel starts.",
        }));
        body.push_str("<div>");
        body.push_str(&form::toggle(
            "Look up names through the server",
            "Otherwise your DNS servers see your own address, and your provider can see which sites you open. Ad blocking works either way.",
            "tunnel.dns",
            tunnel.dns,
        ));
        body.push_str("</div>");
        body.push_str(&para("Devices that use the server get no IPv6 internet, because it would go around the tunnel. The router's own traffic, such as blocklists, always goes out the normal way."));
        out.push_str(&panel("If the server stops answering", "", &body));
        out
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
            r#"{}<div class="actions">{}{}{}{}{}{}</div>"#,
            para("Nothing is hidden: these are the files your settings turn into, including changes not applied yet."),
            file("Firewall (nftables)", "nftables"),
            file("Addresses and DNS (dnsmasq)", "dnsmasq"),
            file("Wi-Fi (hostapd)", "hostapd"),
            file("Network ports (systemd-networkd)", "networkd"),
            file("VPN (WireGuard)", "wireguard"),
            file("Remote server (sing-box)", "tunnel"),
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
            "server-use" => {
                let missing = self.draft.tunnel.missing();
                if let (false, Some(what)) = (self.draft.tunnel.enabled, missing) {
                    self.say(&format!("Fill in {what} first, or paste a link."));
                    self.forget_forms();
                } else {
                    self.edit(|draft| draft.tunnel.enabled = !draft.tunnel.enabled);
                }
            }
            "server-kind" => {
                let word = element.get_attribute("data-value").unwrap_or_default();
                let kind = match word.as_str() {
                    "websocket" => TunnelKind::Websocket,
                    "trojan" => TunnelKind::Trojan,
                    "ssh" => TunnelKind::Ssh,
                    _ => TunnelKind::Reality,
                };
                let was_on = self.draft.tunnel.enabled;
                self.edit(|draft| {
                    let tunnel = &mut draft.tunnel;
                    // The usual port of the kind, unless another was chosen.
                    let usual = |kind| if kind == TunnelKind::Ssh { 22 } else { 443 };
                    if tunnel.port == usual(tunnel.kind) {
                        tunnel.port = usual(kind);
                    }
                    tunnel.kind = kind;
                    // Half filled in, it cannot be used: off until it is.
                    tunnel.enabled &= tunnel.missing().is_none();
                });
                if was_on && !self.draft.tunnel.enabled {
                    self.say("Switched off until its details are filled in.");
                }
            }
            "server-link" => {
                let body = r#"<p>Links that start with vless://, trojan:// or ssh:// work. A link is a key to your server: keep it to yourself.</p><label class="field">Link<textarea id="server-link" spellcheck="false" autocomplete="off" required></textarea></label>"#;
                sheet::ask("Paste a link", body, "Use this link", false, || {
                    with(|app| {
                        app.request(ClientMsg::TunnelLink {
                            link: field("server-link"),
                        })
                    });
                });
            }
            "server-setup" => {
                let sni = &self.draft.tunnel.sni;
                let sni = if sni.is_empty() { "www.example.com" } else { sni };
                let body = format!(
                    r#"<p>Rent a small Debian or Ubuntu server in the place you want to come out. Log in to it and run this:</p><pre class="file wrap" tabindex="0">curl -fsSL https://raw.githubusercontent.com/maxmaster55/hearth/main/scripts/beacon-server.sh | sudo sh -s -- --sni {}</pre><p>Put a website you choose after --sni. That name is what anyone watching the line sees. A well-known site that supports TLS 1.3 and is hosted near your server fits best.</p><p>It installs sing-box, makes keys that exist only on that server, and prints a link. Paste the link here.</p>"#,
                    dom::esc(sni)
                );
                sheet::ask("Set up a new server", &body, "Done", false, || {});
            }
            "server-key" => {
                let body = r#"<p>The whole file, from BEGIN to END. A key with a passphrase does not work. Leave it empty to use the password. Beacon stores it and does not show it again.</p><label class="field">Private key<textarea id="server-key" spellcheck="false" autocomplete="off"></textarea></label>"#;
                sheet::ask("SSH private key", body, "Save", false, || {
                    let key = field("server-key");
                    let key = if key.is_empty() { key } else { key + "\n" };
                    with(|app| {
                        app.edit(|draft| {
                            draft.tunnel.private_key = key;
                            draft.tunnel.enabled &= draft.tunnel.missing().is_none();
                        })
                    });
                });
            }
            "server-test" => {
                if let Some(what) = self.draft.tunnel.missing() {
                    self.say(&format!("Fill in {what} first, or paste a link."));
                } else {
                    self.say("Trying the server. This takes up to 10 seconds.");
                    self.request(ClientMsg::TestTunnel);
                }
            }
            "server-device" => {
                let mac = element.get_attribute("data-mac").unwrap_or_default();
                self.edit(|draft| {
                    let rule = draft.rule_mut(&mac);
                    rule.tunnel = !rule.tunnel;
                });
            }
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

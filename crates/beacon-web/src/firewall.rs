//! The firewall page: port forwards, the rules between zones, and today's
//! figures.

use hearth_proto::net::{Action, Forward, Proto, Rule, Zone};
use hearth_ui::{dom, fmt, sheet};
use web_sys::Element;

use crate::devices::{blob_of, icon_for};
use crate::{form, with, App};

const PROTOS: [(&str, &str); 3] = [("tcp", "TCP"), ("udp", "UDP"), ("both", "TCP and UDP")];
const ZONES: [(&str, &str); 5] = [
    ("home", "Home"),
    ("internet", "Internet"),
    ("guest", "Guest Wi-Fi"),
    ("vpn", "VPN"),
    ("router", "The router itself"),
];

fn zone_word(zone: Zone) -> &'static str {
    match zone {
        Zone::Home => "Home",
        Zone::Internet => "Internet",
        Zone::Guest => "Guest Wi-Fi",
        Zone::Vpn => "VPN",
        Zone::Router => "router",
    }
}

fn proto_word(proto: Proto) -> &'static str {
    match proto {
        Proto::Tcp => "TCP",
        Proto::Udp => "UDP",
        Proto::Both => "TCP and UDP",
    }
}

/// The value of a sheet control, text box or select.
pub(crate) fn field(id: &str) -> String {
    js_sys::Reflect::get(&dom::id(id), &"value".into())
        .ok()
        .and_then(|value| value.as_string())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn options(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(v, l)| (v.to_string(), l.to_string()))
        .collect()
}

/// A select for a sheet: it has an id to read, not a path.
fn sheet_select(label: &str, id: &str, current: &str, pairs: &[(String, String)]) -> String {
    form::select(label, "", "", current, pairs).replace(r#"data-path="""#, &format!(r#"id="{id}""#))
}

fn sheet_text(label: &str, id: &str, value: &str, extra: &str) -> String {
    format!(
        r#"<label class="field">{}<input id="{id}" type="text" value="{}" autocomplete="off" spellcheck="false" {extra}></label>"#,
        dom::esc(label),
        dom::esc(value)
    )
}

impl App {
    pub(crate) fn render_firewall(&mut self) {
        let dropped = self.snap.firewall.dropped;
        dom::text(&dom::id("fw-dropped"), &fmt::count(dropped));
        dom::text(
            &dom::id("fw-conns"),
            &fmt::count(self.snap.firewall.connections),
        );
        let draft = &self.draft;
        let open = draft.firewall.forwards.iter().filter(|f| f.enabled).count()
            + usize::from(draft.vpn.enabled);
        dom::text(&dom::id("fw-open"), &open.to_string());
        dom::text(
            &dom::id("fw-open-unit"),
            if open == 1 { "port" } else { "ports" },
        );

        let applied = &self.staged.applied.firewall;
        let who = |ip: &str| {
            self.snap
                .devices
                .iter()
                .find(|d| d.ip == ip)
                .map_or_else(|| ip.to_owned(), |d| d.name.clone())
        };
        let mut rows = String::new();
        for (index, forward) in draft.firewall.forwards.iter().enumerate() {
            let target = self.snap.devices.iter().find(|d| d.ip == forward.to);
            let pending = applied.forwards.iter().find(|f| f.id == forward.id) != Some(forward);
            rows.push_str(&format!(
                r#"<div class="item roomy"><span class="{blob}">{icon}</span><span class="grow"><b>{name}</b><span class="sub">To {to}</span></span><span class="meta">{pending}<span class="route" aria-label="Internet port {port} to port {to_port}">{port}{arrow}{to_port}</span><span class="tag">{proto}</span></span><button class="more" type="button" data-act="edit-forward" data-id="{id}">Edit</button>{switch}</div>"#,
                blob = blob_of(
                    target.map_or(forward.to.as_str(), |d| d.mac.as_str()),
                    forward.enabled
                ),
                icon = dom::icon(icon_for(target.map_or("", |d| d.kind.as_str()))),
                arrow = dom::icon("arrow-right"),
                name = dom::esc(&forward.name),
                port = forward.port,
                to = dom::esc(&who(&forward.to)),
                to_port = forward.to_port,
                pending = if pending { r#"<span class="tag new">Not applied yet</span>"# } else { "" },
                proto = proto_word(forward.proto),
                id = forward.id,
                switch = form::switch(
                    &format!("Forward {}", forward.name),
                    forward.enabled,
                    &format!(r#"data-toggle="firewall.forwards.{index}.enabled""#)
                ),
            ));
        }
        dom::id("forwards-empty").set_hidden(!rows.is_empty());
        dom::set_html("forwards", rows);

        // The built-in rules first, in words; then the person's own.
        let built_in = |action: &str, bad: bool, title: &str, about: &str| {
            format!(
                r#"<div class="item"><span class="tag verdict {}">{action}</span><span class="grow"><b>{title}</b><span class="sub">{about}</span></span><span class="sub">Built in</span></div>"#,
                if bad { "bad" } else { "on" }
            )
        };
        let mut rules = String::new();
        rules.push_str(&built_in(
            "Allow",
            false,
            "Home to internet",
            "Everything going out, behind the router's address",
        ));
        let except = match (draft.wan.ping, draft.vpn.enabled) {
            (true, true) => format!("Except pings and the VPN on port {}", draft.vpn.port),
            (true, false) => "Except pings".to_owned(),
            (false, true) => format!("Except the VPN on port {}", draft.vpn.port),
            (false, false) => "No exceptions".to_owned(),
        };
        rules.push_str(&built_in("Drop", true, "Internet to router", &except));
        rules.push_str(&built_in(
            "Drop",
            true,
            "Internet to home",
            "Except the port forwards above",
        ));
        if draft.wifi.guest.enabled {
            rules.push_str(&built_in(
                "Reject",
                true,
                "Guest Wi-Fi to home",
                "Guests reach the internet only",
            ));
        }
        if draft.vpn.enabled {
            rules.push_str(&built_in(
                "Allow",
                false,
                "VPN to home",
                "Your own devices, from anywhere",
            ));
        }
        for (index, rule) in draft.firewall.rules.iter().enumerate() {
            let (word, bad) = match rule.action {
                Action::Allow => ("Allow", false),
                Action::Drop => ("Drop", true),
                Action::Reject => ("Reject", true),
            };
            let mut about = format!("{} to {}", zone_word(rule.from), zone_word(rule.to));
            if !rule.source.is_empty() {
                about.push_str(&format!(", from {}", who(&rule.source)));
            }
            if !rule.dest.is_empty() {
                about.push_str(&format!(", to {}", who(&rule.dest)));
            }
            match (rule.proto, rule.port) {
                (Some(proto), 0) => about.push_str(&format!(", {}", proto_word(proto))),
                (Some(proto), port) => {
                    about.push_str(&format!(", {} port {port}", proto_word(proto)))
                }
                (None, _) => {}
            }
            rules.push_str(&format!(
                r#"<div class="item roomy"><span class="tag verdict {}">{word}</span><span class="grow"><b>{}</b><span class="sub">{}</span></span><button class="more" type="button" data-act="edit-rule" data-id="{}">Edit</button>{}</div>"#,
                if bad { "bad" } else { "on" },
                dom::esc(&rule.name),
                dom::esc(&about),
                rule.id,
                form::switch(&rule.name, rule.enabled, &format!(r#"data-toggle="firewall.rules.{index}.enabled""#)),
            ));
        }
        dom::set_html("rules", rules);
    }

    fn forward_sheet(&mut self, existing: Option<Forward>, to: &str) {
        let editing = existing.is_some();
        let forward = existing.unwrap_or_else(|| Forward {
            id: self.draft.next_id(),
            to: to.to_owned(),
            enabled: true,
            ..Forward::default()
        });
        // Devices with an address, to pick from; anything else can be typed.
        let mut devices: Vec<(String, String)> = self
            .snap
            .devices
            .iter()
            .filter(|d| !d.ip.is_empty())
            .map(|d| (d.ip.clone(), format!("{} ({})", d.name, d.ip)))
            .collect();
        devices.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
        let port = |n: u16| if n == 0 { String::new() } else { n.to_string() };
        let body = format!(
            r#"<div class="form">{}{}<div class="form wide">{}{}</div>{}{}</div>"#,
            sheet_text(
                "Name",
                "f-name",
                &forward.name,
                r#"placeholder="Jellyfin" required"#
            ),
            sheet_select("Device", "f-to", &forward.to, &devices),
            sheet_text(
                "Port on the internet side",
                "f-port",
                &port(forward.port),
                r#"inputmode="numeric" required"#
            ),
            sheet_text(
                "Port on the device",
                "f-to-port",
                &port(forward.to_port),
                r#"inputmode="numeric" placeholder="The same""#
            ),
            sheet_select(
                "Protocol",
                "f-proto",
                &form::word(&forward.proto),
                &options(&PROTOS)
            ),
            if editing {
                format!(
                    r#"<button class="more danger" type="button" data-act="remove-forward" data-id="{}">Remove this forward</button>"#,
                    forward.id
                )
            } else {
                String::new()
            },
        );
        let title = if editing {
            "Edit the forward"
        } else {
            "Forward a port"
        };
        sheet::ask(title, &body, "Save", false, move || {
            let parse = |text: String| text.parse::<u16>().ok().filter(|port| *port > 0);
            let Some(port) = parse(field("f-port")) else {
                return with(|app| app.say("Enter the internet-side port, from 1 to 65535."));
            };
            let to_port = match field("f-to-port") {
                text if text.is_empty() => port,
                text => match parse(text) {
                    Some(port) => port,
                    None => {
                        return with(|app| app.say("Enter the device's port, from 1 to 65535."))
                    }
                },
            };
            let saved = Forward {
                id: forward.id,
                name: field("f-name"),
                proto: serde_json::from_value(field("f-proto").into()).unwrap_or_default(),
                port,
                to: field("f-to"),
                to_port,
                enabled: forward.enabled,
            };
            with(|app| {
                app.edit(|draft| {
                    let list = &mut draft.firewall.forwards;
                    match list.iter_mut().find(|f| f.id == saved.id) {
                        Some(slot) => *slot = saved,
                        None => list.push(saved),
                    }
                })
            });
        });
    }

    fn rule_sheet(&mut self, existing: Option<Rule>) {
        let editing = existing.is_some();
        let rule = existing.unwrap_or_else(|| Rule {
            id: self.draft.next_id(),
            to: Zone::Internet,
            enabled: true,
            ..Rule::default()
        });
        let mut protos = vec![("any".to_owned(), "Any".to_owned())];
        protos.extend(options(&PROTOS));
        let proto = rule
            .proto
            .map_or_else(|| "any".to_owned(), |p| form::word(&p));
        let actions = options(&[
            ("drop", "Drop silently"),
            ("reject", "Refuse"),
            ("allow", "Allow"),
        ]);
        // Rules cannot start at the router.
        let from: Vec<(String, String)> = options(&ZONES[..4]);
        let body = format!(
            r#"<div class="form">{}{}<div class="form wide">{}{}</div><div class="form wide">{}{}</div><div class="form wide">{}{}</div>{}</div>"#,
            sheet_text(
                "Name",
                "r-name",
                &rule.name,
                r#"placeholder="Camera stays home" required"#
            ),
            sheet_select(
                "What to do",
                "r-action",
                &form::word(&rule.action),
                &actions
            ),
            sheet_select("From", "r-from", &form::word(&rule.from), &from),
            sheet_select("To", "r-to", &form::word(&rule.to), &options(&ZONES)),
            sheet_text(
                "Only from this address",
                "r-source",
                &rule.source,
                r#"placeholder="Any""#
            ),
            sheet_text(
                "Only to this address",
                "r-dest",
                &rule.dest,
                r#"placeholder="Any""#
            ),
            sheet_select("Protocol", "r-proto", &proto, &protos),
            sheet_text(
                "Port",
                "r-port",
                &if rule.port == 0 {
                    String::new()
                } else {
                    rule.port.to_string()
                },
                r#"inputmode="numeric" placeholder="Any""#
            ),
            if editing {
                format!(
                    r#"<button class="more danger" type="button" data-act="remove-rule" data-id="{}">Remove this rule</button>"#,
                    rule.id
                )
            } else {
                String::new()
            },
        );
        let title = if editing {
            "Edit the rule"
        } else {
            "Add a rule"
        };
        sheet::ask(title, &body, "Save", false, move || {
            let port = match field("r-port") {
                text if text.is_empty() => 0,
                text => match text.parse::<u16>() {
                    Ok(port) => port,
                    Err(_) => {
                        return with(|app| {
                            app.say("Enter a port from 1 to 65535, or nothing for any.")
                        })
                    }
                },
            };
            let word = |id: &str| serde_json::Value::from(field(id));
            let saved = Rule {
                id: rule.id,
                name: field("r-name"),
                action: serde_json::from_value(word("r-action")).unwrap_or_default(),
                from: serde_json::from_value(word("r-from")).unwrap_or_default(),
                to: serde_json::from_value(word("r-to")).unwrap_or_default(),
                source: field("r-source"),
                dest: field("r-dest"),
                proto: serde_json::from_value(word("r-proto")).ok(),
                port,
                enabled: rule.enabled,
            };
            with(|app| {
                app.edit(|draft| {
                    let list = &mut draft.firewall.rules;
                    match list.iter_mut().find(|r| r.id == saved.id) {
                        Some(slot) => *slot = saved,
                        None => list.push(saved),
                    }
                })
            });
        });
    }

    /// Handles the firewall page's controls. False if `action` is not one.
    pub(crate) fn act_firewall(&mut self, action: &str, element: &Element) -> bool {
        let id: u32 = element
            .get_attribute("data-id")
            .and_then(|id| id.parse().ok())
            .unwrap_or(0);
        match action {
            "add-forward" => {
                let to = element.get_attribute("data-to").unwrap_or_default();
                self.forward_sheet(None, &to);
            }
            "edit-forward" => {
                let forward = self
                    .draft
                    .firewall
                    .forwards
                    .iter()
                    .find(|f| f.id == id)
                    .cloned();
                if forward.is_some() {
                    self.forward_sheet(forward, "");
                }
            }
            "remove-forward" => {
                close_sheet();
                self.edit(|draft| draft.firewall.forwards.retain(|f| f.id != id));
            }
            "add-rule" => self.rule_sheet(None),
            "edit-rule" => {
                let rule = self
                    .draft
                    .firewall
                    .rules
                    .iter()
                    .find(|r| r.id == id)
                    .cloned();
                if rule.is_some() {
                    self.rule_sheet(rule);
                }
            }
            "remove-rule" => {
                close_sheet();
                self.edit(|draft| draft.firewall.rules.retain(|r| r.id != id));
            }
            _ => return false,
        }
        true
    }
}

/// Closes the sheet without running its confirm action.
pub(crate) fn close_sheet() {
    use wasm_bindgen::JsCast;
    let dialog: web_sys::HtmlDialogElement = dom::id("sheet").unchecked_into();
    dialog.close_with_return_value("cancel");
}

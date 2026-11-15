//! The device list and one device's page: who is on the network, what each
//! is using, and the rules the router applies to it.

use hearth_proto::net::{ClientMsg, Device, DeviceRule, Medium};
use hearth_ui::{dom, fmt, sheet};
use web_sys::Element;

use crate::{form, with, App};

const FILTERS: [(&str, &str); 6] = [
    ("all", "All"),
    ("online", "Online"),
    ("wifi", "Wi-Fi"),
    ("cable", "Cable"),
    ("blocked", "Blocked"),
    ("new", "New"),
];

/// The icon for what a device is guessed to be.
pub(crate) fn icon_for(kind: &str) -> &'static str {
    match kind {
        "phone" => "smartphone",
        "laptop" => "laptop",
        "tv" => "tv",
        "printer" => "printer",
        "camera" => "cctv",
        "speaker" => "speaker",
        "console" => "gamepad-2",
        "server" => "server",
        "chip" => "cpu",
        _ => "monitor-smartphone",
    }
}

/// The shape and colour behind a row's icon. Rows cycle through four.
pub(crate) fn blob(index: usize, lively: bool) -> String {
    if lively {
        format!("blob b{}", index % 4)
    } else {
        "blob boff".to_owned()
    }
}

pub(crate) fn medium_word(device: &Device) -> &'static str {
    if !device.online {
        return "Away";
    }
    match device.medium {
        Medium::Cable => "Cable",
        Medium::Wifi2 => "Wi-Fi 2.4 GHz",
        Medium::Wifi5 => "Wi-Fi 5 GHz",
        Medium::Vpn => "VPN",
        Medium::Unknown => "Connected",
    }
}

fn wireless(device: &Device) -> bool {
    matches!(device.medium, Medium::Wifi2 | Medium::Wifi5)
}

/// "3 hours ago", for when a device was last seen.
fn ago(then: u64) -> String {
    let now = (js_sys::Date::now() / 1000.0) as u64;
    match now.saturating_sub(then) {
        // Known from an earlier run, not seen in this one.
        _ if then == 0 => "before Beacon last started".to_owned(),
        s if s < 90 => "a moment ago".to_owned(),
        s => format!("{} ago", fmt::duration(s)),
    }
}

impl App {
    fn blocked(&self, mac: &str) -> bool {
        self.draft.rule_for(mac).is_some_and(|rule| rule.blocked)
    }

    fn matches(&self, device: &Device, filter: &str) -> bool {
        match filter {
            "online" => device.online,
            "wifi" => device.online && wireless(device),
            "cable" => device.online && device.medium == Medium::Cable,
            "blocked" => self.blocked(&device.mac),
            "new" => device.is_new,
            _ => true,
        }
    }

    pub(crate) fn render_devices(&mut self) {
        let chips: String = FILTERS
            .iter()
            .map(|(id, label)| {
                let count = self.snap.devices.iter().filter(|d| self.matches(d, id)).count();
                format!(
                    r#"<button class="filter" type="button" data-act="dev-filter" data-filter="{id}" aria-pressed="{}">{label} {count}</button>"#,
                    *id == self.dev_filter
                )
            })
            .collect();
        dom::set_html("dev-filters", chips);

        let query = &self.dev_query;
        let found = |device: &&Device| {
            query.is_empty()
                || [
                    &device.name,
                    &device.ip,
                    &device.vendor,
                    &device.hostname,
                    &device.mac,
                ]
                .iter()
                .any(|text| text.to_lowercase().contains(query.as_str()))
        };
        let mut rows = String::new();
        let shown = self
            .snap
            .devices
            .iter()
            .filter(|d| self.matches(d, &self.dev_filter))
            .filter(found);
        for (index, device) in shown.enumerate() {
            let blocked = self.blocked(&device.mac);
            let sub = if device.online {
                [device.ip.as_str(), device.vendor.as_str()]
                    .iter()
                    .filter(|part| !part.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" · ")
            } else {
                format!("Last seen {}", ago(device.last_seen))
            };
            let mut tags = String::new();
            if device.is_new {
                tags.push_str(r#"<span class="tag new">New</span>"#);
            }
            if blocked {
                tags.push_str(r#"<span class="tag bad">Blocked</span>"#);
            }
            rows.push_str(&format!(
                r##"<div class="item"><span class="{blob}">{icon}</span><a class="grow" href="#device/{mac}"><b>{name}</b><span class="sub">{sub}</span></a>{tags}<span class="tag">{medium}</span><span class="rate">{rate}</span>{switch}</div>"##,
                blob = blob(index, device.online && !blocked),
                icon = dom::icon(icon_for(&device.kind)),
                mac = dom::esc(&device.mac),
                name = dom::esc(&device.name),
                sub = dom::esc(&sub),
                medium = medium_word(device),
                rate = if device.online { fmt::rate(device.down) } else { String::new() },
                switch = form::switch(
                    &format!("Internet access for {}", device.name),
                    !blocked,
                    &format!(r#"data-act="toggle-block" data-mac="{}""#, dom::esc(&device.mac))
                ),
            ));
        }
        let empty = dom::id("dev-empty");
        empty.set_hidden(!rows.is_empty());
        dom::text(
            &empty,
            if self.snap.devices.is_empty() {
                "No devices have been seen yet. They appear here as they join the network."
            } else {
                "No device matches. Try another filter or search."
            },
        );
        dom::set_html("dev-list", rows);
    }

    pub(crate) fn render_device(&mut self) {
        let mac = self.arg.clone();
        let Some(device) = self.device(&mac).cloned() else {
            // Forgotten, or a stale link.
            if self.online && !self.snap.devices.is_empty() {
                dom::go("devices");
            }
            return;
        };
        let blank = DeviceRule::new(&mac);
        let rule = self.draft.rule_for(&mac).unwrap_or(&blank);
        let state = if device.online {
            format!("Online · {}", medium_word(&device))
        } else {
            format!("Away · last seen {}", ago(device.last_seen))
        };
        dom::set_html(
            "device-hero",
            format!(
                r#"<span class="blob">{}</span><div class="app-title"><h1>{}</h1><p>{}</p></div><div class="app-main"><button class="primary small" type="button" data-act="rename" data-mac="{mac}">Rename</button></div>"#,
                dom::icon(icon_for(&device.kind)),
                dom::esc(&device.name),
                dom::esc(&state)
            ),
        );
        let split = |text: String| {
            let (number, unit) = text
                .split_once(' ')
                .map(|(n, u)| (n.to_owned(), u.to_owned()))
                .unwrap_or((text, String::new()));
            (number, unit)
        };
        for (id, text) in [
            ("device-down", fmt::rate(device.down)),
            ("device-up", fmt::rate(device.up)),
            ("device-today", fmt::size(device.today)),
        ] {
            let (number, unit) = split(text);
            dom::text(&dom::id(id), &number);
            dom::text(&dom::id(&format!("{id}-unit")), &unit);
        }

        let fixed = !rule.fixed_ip.is_empty();
        let act = |name: &str| format!(r#"data-act="{name}" data-mac="{mac}""#);
        let mut rules = String::new();
        rules.push_str(&form::row(
            "Internet access",
            "Off cuts it from the internet, not from the house.",
            &form::switch("Internet access", !rule.blocked, &act("toggle-block")),
        ));
        rules.push_str(&form::row(
            "Always the same address",
            &if fixed {
                format!("{} is reserved for it.", rule.fixed_ip)
            } else if device.ip.is_empty() {
                "It has no address yet.".to_owned()
            } else {
                format!(
                    "It has {} for now; the router may hand it another.",
                    device.ip
                )
            },
            &form::switch("Always the same address", fixed, &act("toggle-fixed")),
        ));
        let times = format!(
            r#"<span class="times"><input type="time" value="{}" aria-label="Bedtime starts" data-act-change="bed-from" data-mac="{mac}">to<input type="time" value="{}" aria-label="Bedtime ends" data-act-change="bed-to" data-mac="{mac}">{}</span>"#,
            dom::esc(&rule.bed_from),
            dom::esc(&rule.bed_to),
            form::switch("Bedtime", rule.bedtime, &act("toggle-bedtime"))
        );
        rules.push_str(&form::row(
            "Bedtime",
            "No internet between these times, every day.",
            &times,
        ));
        rules.push_str(&form::row(
            "Speed limit",
            &match (rule.limit_mbit, fixed) {
                (0, true) => "Unlimited.".to_owned(),
                (0, false) => "Unlimited. A limit needs the address reserved first.".to_owned(),
                (limit, _) => format!("At most {limit} Mb/s in each direction."),
            },
            &format!(
                r#"<button class="more" type="button" {}>Set</button>"#,
                act("limit")
            ),
        ));
        dom::set_html("device-rules", rules);

        let fact = |name: &str, value: &str, mono: bool| {
            if value.is_empty() {
                String::new()
            } else {
                format!(
                    r#"<dt>{name}</dt><dd{}>{}</dd>"#,
                    if mono { r#" class="mono""# } else { "" },
                    dom::esc(value)
                )
            }
        };
        let forwards: Vec<String> = self
            .draft
            .firewall
            .forwards
            .iter()
            .filter(|f| f.to == device.ip && !device.ip.is_empty())
            .map(|f| format!("{} ({})", f.port, f.name))
            .collect();
        let mut facts = String::new();
        facts.push_str(&fact("Address", &device.ip, false));
        facts.push_str(&fact("Hardware address", &device.mac, true));
        facts.push_str(&fact("Maker", &device.vendor, false));
        let signal = device
            .signal_dbm
            .map(|dbm| format!(", signal {dbm} dBm"))
            .unwrap_or_default();
        facts.push_str(&fact(
            "Connection",
            &format!("{}{signal}", medium_word(&device)),
            false,
        ));
        facts.push_str(&fact("Calls itself", &device.hostname, true));
        facts.push_str(&fact(
            "First seen",
            &fmt::day_time(device.first_seen),
            false,
        ));
        facts.push_str(&fact(
            "Forwarded ports",
            &if forwards.is_empty() {
                "None".to_owned()
            } else {
                forwards.join(", ")
            },
            false,
        ));
        dom::set_html("device-facts", facts);
        let mut actions = format!(
            r#"<button class="more" type="button" {}>Wake it up</button><button class="more" type="button" data-act="add-forward" data-to="{}">Forward a port</button>"#,
            act("wake"),
            dom::esc(&device.ip)
        );
        if !device.online {
            actions.push_str(&format!(
                r#"<button class="more danger" type="button" {}>Forget</button>"#,
                act("forget")
            ));
        }
        dom::set_html("device-actions", actions);
    }

    fn edit_rule(&mut self, mac: &str, change: impl FnOnce(&mut DeviceRule)) {
        self.edit(|draft| change(draft.rule_mut(mac)));
    }

    /// Handles the device pages' controls. False if `action` is not one.
    pub(crate) fn act_device(&mut self, action: &str, element: &Element) -> bool {
        let mac = element.get_attribute("data-mac").unwrap_or_default();
        let name = self
            .device(&mac)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        match action {
            "dev-filter" => {
                self.dev_filter = element.get_attribute("data-filter").unwrap_or_default();
                self.render_devices();
            }
            "toggle-block" => {
                let blocked = self.blocked(&mac);
                self.edit_rule(&mac, |rule| rule.blocked = !blocked);
            }
            "block" => {
                self.edit_rule(&mac, |rule| rule.blocked = true);
                self.request(ClientMsg::SeenDevice { mac });
                self.say(&format!("{name} will be blocked once you apply."));
            }
            "seen" => self.request(ClientMsg::SeenDevice { mac }),
            "toggle-fixed" => {
                let ip = self.device(&mac).map(|d| d.ip.clone()).unwrap_or_default();
                let fixed = self
                    .draft
                    .rule_for(&mac)
                    .is_some_and(|r| !r.fixed_ip.is_empty());
                if !fixed && ip.is_empty() {
                    self.say("It has no address to reserve yet.");
                    return true;
                }
                self.edit_rule(&mac, |rule| {
                    rule.fixed_ip = if fixed { String::new() } else { ip };
                    if fixed {
                        // A limit is matched by address, so it goes too.
                        rule.limit_mbit = 0;
                    }
                });
            }
            "toggle-bedtime" => {
                let on = self.draft.rule_for(&mac).is_some_and(|r| r.bedtime);
                self.edit_rule(&mac, |rule| rule.bedtime = !on);
            }
            "limit" => {
                let rule = self
                    .draft
                    .rule_for(&mac)
                    .cloned()
                    .unwrap_or_else(|| DeviceRule::new(&mac));
                if rule.fixed_ip.is_empty() {
                    self.say("Switch on \"Always the same address\" first: the limit follows the address.");
                    return true;
                }
                let current = if rule.limit_mbit == 0 {
                    String::new()
                } else {
                    rule.limit_mbit.to_string()
                };
                let body = format!(
                    r#"<label class="field">Megabits per second, each way<input id="sheet-input" type="text" inputmode="numeric" value="{current}" placeholder="No limit" autocomplete="off"></label><p>Leave it empty for no limit.</p>"#
                );
                sheet::ask(
                    &format!("Speed limit for {name}"),
                    &body,
                    "Set",
                    false,
                    move || {
                        let text = dom::input("sheet-input").value();
                        let text = text.trim();
                        match (text.is_empty(), text.parse::<u32>()) {
                            (true, _) => {
                                with(|app| app.edit_rule(&mac, |rule| rule.limit_mbit = 0))
                            }
                            (false, Ok(limit)) => {
                                with(|app| app.edit_rule(&mac, |rule| rule.limit_mbit = limit))
                            }
                            (false, Err(_)) => {
                                with(|app| app.say("Enter a whole number of megabits, or nothing."))
                            }
                        }
                    },
                );
            }
            "rename" => {
                let shown = self
                    .device(&mac)
                    .filter(|d| d.named)
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                sheet::ask_text("Name this device", "Name", &shown, "Save", move |name| {
                    with(|app| app.request(ClientMsg::RenameDevice { mac, name }));
                });
            }
            "wake" => self.request(ClientMsg::Wake { mac }),
            "forget" => {
                let body = format!(
                    "<p>{} is removed from the list. Its rules stay until you change them, and it shows up as new if it comes back.</p>",
                    dom::esc(&name)
                );
                sheet::ask("Forget this device?", &body, "Forget", true, move || {
                    with(|app| {
                        app.request(ClientMsg::ForgetDevice { mac });
                        dom::go("devices");
                    });
                });
            }
            _ => return false,
        }
        true
    }

    /// A bedtime clock changed.
    pub(crate) fn set_bedtime(&mut self, which: &str, mac: &str, value: &str) {
        let value = value.to_owned();
        self.edit_rule(mac, |rule| {
            if which == "bed-from" {
                rule.bed_from = value;
            } else {
                rule.bed_to = value;
            }
        });
    }
}

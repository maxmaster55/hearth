//! The settings page: notifications, updates, Hearth's own release,
//! people, password, power.

use hearth_proto::{ClientMsg, HearthRelease, PowerAction};

use crate::{dom, sheet, with, Ui};

impl Ui {
    pub(crate) fn open_settings(&mut self) {
        self.load(ClientMsg::Accounts);
        self.load(ClientMsg::HearthRelease);
        dom::input("notify-url").set_value(&self.notify_url);
        let power = self.caps.power;
        dom::id("power-actions").set_hidden(!power);
        dom::text(
            &dom::id("power-text"),
            if power {
                "Restarting or shutting down stops every app until the server is back."
            } else {
                "Power controls are off. Start hearthd with --allow-power to restart or shut down the server from here."
            },
        );
        let feature = |on: bool, name: &str, flag: &str| {
            if on {
                format!("{name} is on.")
            } else {
                format!("{name} is off; start hearthd with {flag} to turn it on.")
            }
        };
        let mut about = format!("Hearth {}. ", env!("CARGO_PKG_VERSION"));
        if self.demo {
            about.push_str(
                "Docker is simulated (--demo), so nothing here touches real containers. ",
            );
        }
        about.push_str(&feature(
            self.caps.terminal,
            "The terminal",
            "--allow-terminal",
        ));
        about.push(' ');
        about.push_str(&feature(self.caps.files, "The file browser", "--files DIR"));
        about.push(' ');
        about.push_str(&feature(self.caps.mount, "Disk controls", "--allow-mount"));
        dom::text(&dom::id("about-text"), &about);
    }

    pub(crate) fn on_hearth_release(&mut self, release: HearthRelease) {
        let text = if release.text.is_empty() {
            format!("This is Hearth {}. Hearth looks for a new release once a day when systemd runs it.", release.current)
        } else {
            release.text
        };
        dom::text(&dom::id("hearth-release-text"), &text);
        dom::id("update-hearth").set_hidden(!(release.ready && release.can_apply));
    }

    pub(crate) fn on_accounts(&mut self, names: Vec<String>, samba: bool) {
        let mut text = "Everyone here can log in and is an admin.".to_owned();
        if samba {
            text.push_str(" Each person's Samba account follows their password. A password set before that reaches Samba the next time it is changed.");
        }
        dom::text(&dom::id("accounts-text"), &text);
        let last = names.len() == 1;
        let rows: String = names
            .iter()
            .map(|name| {
                let remove = if last {
                    String::new()
                } else {
                    format!(
                        r#"<button class="more danger" data-account-remove="{0}" type="button">Remove</button>"#,
                        dom::esc(name)
                    )
                };
                format!(
                    r#"<div class="source"><div class="device-name">{}</div><span class="device-actions">{remove}</span></div>"#,
                    dom::esc(name)
                )
            })
            .collect();
        self.html("accounts", rows);
    }

    pub(crate) fn on_settings(&mut self, notify_url: String) {
        self.notify_url = notify_url;
        dom::input("notify-url").set_value(&self.notify_url);
        self.say(
            if self.notify_url.is_empty() {
                "Notifications are off."
            } else {
                "Notification address saved."
            },
            None,
        );
    }
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("notify-form"), "submit", |e: web_sys::Event| {
        e.prevent_default();
        let url = dom::input("notify-url").value();
        with(|ui| ui.request(ClientMsg::SetNotify { url }));
    });
    dom::listen_forever(&dom::id("notify-test"), "click", |_: web_sys::Event| {
        with(|ui| ui.request(ClientMsg::TestNotify));
    });
    dom::listen_forever(&dom::id("check-updates"), "click", |_: web_sys::Event| {
        with(|ui| ui.request(ClientMsg::CheckUpdates));
    });
    dom::listen_forever(&dom::id("check-hearth"), "click", |_: web_sys::Event| {
        dom::text(&dom::id("hearth-release-text"), "Looking for a new Hearth…");
        with(|ui| ui.request(ClientMsg::CheckHearth));
    });
    dom::listen_forever(&dom::id("update-hearth"), "click", |_: web_sys::Event| {
        sheet::ask(
            "Update Hearth?",
            "<p>Hearth installs the new version and restarts into it. The page reconnects in a few seconds; your apps keep running.</p>",
            "Update",
            false,
            || with(|ui| ui.request(ClientMsg::UpdateHearth)),
        );
    });
    dom::listen_forever(&dom::id("account-add"), "click", |_: web_sys::Event| {
        let body = r#"<label class="field">Name<input id="account-name" type="text" maxlength="31" autocomplete="off" autocapitalize="none" spellcheck="false" required></label>
<label class="field">Password (8 characters or more)<input id="account-password" type="password" autocomplete="new-password" required></label>
<p>They can do everything you can. Names are lowercase letters, digits, - and _.</p>"#;
        sheet::ask("Add a person", body, "Add", false, || {
            let name = dom::input("account-name").value().trim().to_lowercase();
            let password = dom::input("account-password").value();
            with(|ui| ui.request(ClientMsg::AddAccount { name, password }));
        });
    });
    dom::listen_forever(&dom::id("accounts"), "click", |e: web_sys::Event| {
        let Some(name) = dom::hit(&e, "[data-account-remove]")
            .and_then(|b| b.get_attribute("data-account-remove"))
        else {
            return;
        };
        sheet::ask(
            &format!("Remove {name}?"),
            "<p>They are logged out everywhere and can no longer log in.</p>",
            "Remove",
            true,
            move || with(|ui| ui.request(ClientMsg::RemoveAccount { name })),
        );
    });
    dom::listen_forever(&dom::id("password-form"), "submit", |e: web_sys::Event| {
        e.prevent_default();
        hearth_ui::gate::change_password();
    });
    dom::listen_forever(&dom::id("power-actions"), "click", |e: web_sys::Event| {
        let Some(kind) = dom::hit(&e, "[data-power]").and_then(|b| b.get_attribute("data-power"))
        else {
            return;
        };
        let (action, title, text, ok) = if kind == "restart" {
            (
                PowerAction::Restart,
                "Restart the server?",
                "Every app stops until it is back, usually a minute or two.",
                "Restart",
            )
        } else {
            (PowerAction::ShutDown, "Shut down the server?", "It stays off until someone presses its power button. Hearth cannot turn it back on.", "Shut down")
        };
        sheet::ask(title, &format!("<p>{text}</p>"), ok, true, move || {
            with(|ui| ui.request(ClientMsg::Power { action }));
        });
    });
}

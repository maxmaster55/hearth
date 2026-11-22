//! The settings page: notifications, updates, password, power.

use hearth_proto::{ClientMsg, PowerAction};

use crate::{dom, sheet, with, Ui};

impl Ui {
    pub(crate) fn open_settings(&mut self) {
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

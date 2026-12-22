//! Hearth's side of the shared login gate.

use hearth_ui::gate::Hooks;
pub(crate) use hearth_ui::gate::{boot, log_out, submit};
pub(crate) use hearth_ui::http::{api, Body};

use crate::with;

pub(crate) fn init() {
    hearth_ui::gate::init(Hooks {
        thing: "server",
        daemon: "hearthd",
        enter: || {
            with(|ui| ui.retries = 0);
            crate::connect();
        },
        unreachable: || {
            with(|ui| ui.set_online(false));
            crate::retry_later();
        },
        appear: |form| with(|ui| crate::rise(&mut ui.anim, form, 0.0)),
        nudge: || with(|ui| ui.nudge_gate()),
        say: |text| with(|ui| ui.say(text, None)),
        leave: || {
            with(|ui| {
                ui.close_socket();
                ui.new_chat();
            })
        },
    });
}

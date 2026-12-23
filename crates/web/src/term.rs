//! The terminal page. The emulator itself is xterm.js, loaded by
//! `web/term.js`; this module chooses where it connects.

use wasm_bindgen::{JsCast, JsValue};

use crate::{dom, with, Ui};

/// Calls `window.hearthTerm.<name>(...args)`.
fn call(name: &str, args: &[JsValue]) {
    let Ok(api) = js_sys::Reflect::get(&dom::window(), &"hearthTerm".into()) else {
        return;
    };
    let Ok(function) = js_sys::Reflect::get(&api, &name.into()) else {
        return;
    };
    if let Ok(function) = function.dyn_into::<js_sys::Function>() {
        let _ = function.apply(&api, &args.iter().collect::<js_sys::Array>());
    }
}

impl Ui {
    /// Lists the host and every running container as places to connect.
    fn fill_term_targets(&mut self) {
        // The page can open before the first snapshot has named the host.
        let host = if self.snap.host.is_empty() {
            String::new()
        } else {
            format!(" ({})", dom::esc(&self.snap.host))
        };
        let mut options = format!(r#"<option value="">This server{host}</option>"#);
        for app in &self.snap.apps {
            for container in app.containers.iter().filter(|c| c.state == "running") {
                options.push_str(&format!(
                    r#"<option value="{}"{}>{}</option>"#,
                    dom::esc(&container.id),
                    if container.id == self.arg {
                        " selected"
                    } else {
                        ""
                    },
                    dom::esc(&container.name)
                ));
            }
        }
        self.html("term-target", options);
    }

    pub(crate) fn open_terminal(&mut self) {
        self.fill_term_targets();
        call(
            "open",
            &[dom::id("term").into(), JsValue::from_str(&self.arg)],
        );
    }

    pub(crate) fn close_terminal(&mut self) {
        call("close", &[]);
    }
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("term-target"), "change", |e: web_sys::Event| {
        let Some(select) = e.target() else { return };
        let value = js_sys::Reflect::get(&select, &"value".into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        // The address carries the choice, so Back returns to the last shell.
        with(|ui| {
            let hash = if value.is_empty() {
                "terminal".to_owned()
            } else {
                format!("terminal/{value}")
            };
            if hash == format!("terminal/{}", ui.arg) || (value.is_empty() && ui.arg.is_empty()) {
                ui.open_terminal();
            } else {
                dom::go(&hash);
            }
        });
    });
}

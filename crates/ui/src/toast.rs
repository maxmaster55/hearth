//! The toast: one line at the bottom of the page that springs in, waits a
//! few seconds and leaves. The page supplies `toast`, `toast-text` and
//! `toast-btn`.

use crate::anim::Anim;
use crate::dom;

const SHOWN_MS: i32 = 4000;

pub struct Toast {
    spring: u32,
    timer: i32,
    /// Called when the time is up; it should call [`Toast::hide`].
    on_timeout: fn(),
}

impl Toast {
    pub fn new(anim: &mut Anim, on_timeout: fn()) -> Toast {
        let element = dom::id("toast");
        let spring = anim.spring(0.0, "default", move |v| {
            dom::style(&element, "opacity", &format!("{:.3}", v.clamp(0.0, 1.0)));
            let value = format!(
                "translateY({:.2}px) scale({:.3})",
                (1.0 - v) * 12.0,
                0.96 + 0.04 * v
            );
            dom::style(&element, "transform", &value);
        });
        Toast {
            spring,
            timer: 0,
            on_timeout,
        }
    }

    /// Shows `text`, with `button` as the label of its one button.
    pub fn say(&mut self, anim: &mut Anim, text: &str, button: &str) {
        // Before the text changes: an inert region's change is not announced.
        let _ = dom::id("toast").remove_attribute("inert");
        dom::text(&dom::id("toast-text"), text);
        dom::text(&dom::id("toast-btn"), button);
        dom::toggle_class(&dom::id("toast"), "on", true);
        anim.to(self.spring, 1.0);
        dom::window().clear_timeout_with_handle(self.timer);
        self.timer = dom::after(SHOWN_MS, self.on_timeout);
    }

    pub fn hide(&mut self, anim: &mut Anim) {
        dom::window().clear_timeout_with_handle(self.timer);
        dom::toggle_class(&dom::id("toast"), "on", false);
        // Only its opacity goes; without this Tab still reaches its button.
        dom::attr(&dom::id("toast"), "inert", "");
        anim.to(self.spring, 0.0);
    }
}

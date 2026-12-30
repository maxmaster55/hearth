//! The toast: one line at the bottom of the page that springs in, stays long
//! enough to read and leaves. The page supplies `toast`, `toast-text` and
//! `toast-btn`.

use std::cell::Cell;
use std::rc::Rc;

use crate::anim::Anim;
use crate::dom;

/// Long enough to read it, in milliseconds: from 4 seconds up to 15.
fn shown_for(text: &str) -> i32 {
    (1500 + 60 * text.chars().count() as i32).clamp(4000, 15_000)
}

/// The time a toast has left. It stands still while the toast is pointed at
/// or has the focus, also when its text changes meanwhile.
#[derive(Default)]
struct Clock {
    timer: Cell<i32>,
    time: Cell<i32>,
    pointed: Cell<bool>,
    /// From the keyboard: a press leaves the focus behind too.
    focused: Cell<bool>,
}

impl Clock {
    fn stop(&self) {
        dom::window().clear_timeout_with_handle(self.timer.take());
    }

    fn start(&self, then: fn()) {
        self.stop();
        if !self.pointed.get() && !self.focused.get() {
            self.timer.set(dom::after(self.time.get(), then));
        }
    }

    /// The toast is going: whatever held it holds the next one no more.
    fn let_go(&self) {
        self.stop();
        self.pointed.set(false);
        self.focused.set(false);
    }
}

pub struct Toast {
    spring: u32,
    clock: Rc<Clock>,
    /// Called when the time is up; it should call [`Toast::hide`].
    on_timeout: fn(),
}

impl Toast {
    pub fn new(anim: &mut Anim, on_timeout: fn()) -> Toast {
        let element = dom::id("toast");
        let clock = Rc::new(Clock::default());
        for event in ["pointerenter", "pointerleave", "focusin", "focusout"] {
            let clock = clock.clone();
            dom::listen_forever(&element, event, move |_: web_sys::Event| {
                if !dom::id("toast").class_list().contains("on") {
                    return;
                }
                match event {
                    "pointerenter" => clock.pointed.set(true),
                    "pointerleave" => clock.pointed.set(false),
                    "focusin" => {
                        let keyboard = dom::id("toast-btn").matches(":focus-visible");
                        clock.focused.set(keyboard.unwrap_or(true));
                    }
                    _ => clock.focused.set(false),
                }
                clock.start(on_timeout);
            });
        }
        let spring = anim.spring(0.0, "default", move |v| {
            // Once it has faded it takes up no room.
            element.set_hidden(v < 0.02 && !element.class_list().contains("on"));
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
            clock,
            on_timeout,
        }
    }

    /// Shows `text`, with `button` as the label of its one button.
    pub fn say(&mut self, anim: &mut Anim, text: &str, button: &str) {
        let toast = dom::id("toast");
        // Before the text changes: a hidden region's change is not announced.
        toast.set_hidden(false);
        let _ = toast.remove_attribute("inert");
        dom::text(&dom::id("toast-text"), text);
        dom::text(&dom::id("toast-btn"), button);
        dom::toggle_class(&toast, "on", true);
        anim.to(self.spring, 1.0);
        self.clock.time.set(shown_for(text));
        self.clock.start(self.on_timeout);
    }

    pub fn hide(&mut self, anim: &mut Anim) {
        self.clock.let_go();
        let toast = dom::id("toast");
        dom::toggle_class(&toast, "on", false);
        // While it fades, Tab no longer reaches its button.
        dom::attr(&toast, "inert", "");
        anim.to(self.spring, 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::shown_for;

    #[test]
    fn a_longer_text_stays_longer() {
        assert_eq!(shown_for("Link copied"), 4000);
        assert_eq!(shown_for(&"a".repeat(100)), 7500);
        assert_eq!(shown_for(&"a".repeat(1000)), 15_000);
    }
}

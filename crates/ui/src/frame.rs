//! The animation loop: frames are requested only while something is moving.

use std::cell::{Cell, RefCell};

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::dom;

thread_local! {
    static FRAME: RefCell<Option<Closure<dyn FnMut(f64)>>> = const { RefCell::new(None) };
    static TICK: Cell<Option<fn(f64) -> bool>> = const { Cell::new(None) };
    static SCHEDULED: Cell<bool> = const { Cell::new(false) };
    static LAST_FRAME: Cell<f64> = const { Cell::new(0.0) };
}

/// Sets what a frame does. `tick` gets the seconds since the last frame and
/// returns whether another frame is needed.
pub fn start(tick: fn(f64) -> bool) {
    TICK.set(Some(tick));
    FRAME.with(|frame| *frame.borrow_mut() = Some(Closure::new(on_frame)));
    kick();
}

/// Makes sure a frame is scheduled. Called whenever a spring gets a target.
pub fn kick() {
    if SCHEDULED.replace(true) {
        return;
    }
    let scheduled = FRAME.with(|frame| match frame.borrow().as_ref() {
        Some(callback) => dom::window()
            .request_animation_frame(callback.as_ref().unchecked_ref())
            .is_ok(),
        None => false,
    });
    if !scheduled {
        SCHEDULED.set(false);
    }
}

fn on_frame(now: f64) {
    SCHEDULED.set(false);
    let last = LAST_FRAME.replace(now);
    // The first frame after a pause has no previous timestamp to measure from.
    let dt = if last == 0.0 {
        1.0 / 60.0
    } else {
        ((now - last) / 1000.0).clamp(0.0, 0.1)
    };
    if TICK.get().is_some_and(|tick| tick(dt)) {
        kick();
    } else {
        LAST_FRAME.set(0.0);
    }
}

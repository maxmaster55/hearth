//! Springs that write straight to the DOM.
//!
//! The physics is `weave_web::Motion`. Each spring carries a closure that
//! applies its value, and one `requestAnimationFrame` loop (see `lib.rs`)
//! advances them all and stops as soon as everything has settled. Because
//! these are springs and not timelines, a new target mid-flight keeps the
//! current position and velocity.

use weave_web::Motion;
use web_sys::HtmlElement;

use crate::dom;

struct Track {
    apply: Box<dyn FnMut(f64)>,
    /// Moving, or settled since the last frame and owed one final apply.
    live: bool,
    /// Released automatically once it settles.
    once: bool,
}

struct Delayed {
    at: f64,
    id: u32,
    target: f64,
}

pub struct Anim {
    motion: Motion,
    tracks: Vec<Option<Track>>,
    delayed: Vec<Delayed>,
    /// Seconds of animation time. Only advances while the frame loop runs.
    clock: f64,
}

impl Anim {
    pub fn new(reduced: bool) -> Self {
        Anim {
            motion: Motion::new(reduced),
            tracks: Vec::new(),
            delayed: Vec::new(),
            clock: 0.0,
        }
    }

    pub fn set_reduced(&mut self, reduced: bool) {
        self.motion.set_reduced(reduced);
    }

    /// A spring resting at `value`. `preset` is a weave token name: "fast",
    /// "default", "expressive" or "gentle".
    pub fn spring(&mut self, value: f64, preset: &str, apply: impl FnMut(f64) + 'static) -> u32 {
        self.add(value, preset, Box::new(apply), false)
    }

    /// A spring that runs from `from` to `to` after `delay` seconds and then
    /// frees itself. For one-off entrances.
    pub fn once(
        &mut self,
        from: f64,
        to: f64,
        preset: &str,
        delay: f64,
        apply: impl FnMut(f64) + 'static,
    ) {
        let id = self.add(from, preset, Box::new(apply), true);
        self.to_after(id, to, delay);
    }

    fn add(&mut self, value: f64, preset: &str, mut apply: Box<dyn FnMut(f64)>, once: bool) -> u32 {
        apply(value);
        let id = self.motion.spring(value, preset);
        let slot = id as usize;
        if self.tracks.len() <= slot {
            self.tracks.resize_with(slot + 1, || None);
        }
        self.tracks[slot] = Some(Track {
            apply,
            live: false,
            once,
        });
        id
    }

    /// Where a spring is heading.
    pub fn target(&self, id: u32) -> f64 {
        self.motion.target(id)
    }

    pub fn to(&mut self, id: u32, target: f64) {
        if (self.motion.target(id) - target).abs() < 1e-9 {
            return;
        }
        self.motion.set_target(id, target);
        if let Some(Some(track)) = self.tracks.get_mut(id as usize) {
            track.live = true;
        }
        crate::frame::kick();
    }

    pub fn to_after(&mut self, id: u32, target: f64, delay: f64) {
        if delay <= 0.0 {
            return self.to(id, target);
        }
        self.delayed.push(Delayed {
            at: self.clock + delay,
            id,
            target,
        });
        crate::frame::kick();
    }

    pub fn release(&mut self, id: u32) {
        self.motion.release(id);
        if let Some(slot) = self.tracks.get_mut(id as usize) {
            *slot = None;
        }
        self.delayed.retain(|d| d.id != id);
    }

    /// Advances every spring by `dt` seconds. Returns whether to keep going.
    pub fn tick(&mut self, dt: f64) -> bool {
        self.clock += dt;
        let clock = self.clock;
        let mut due = Vec::new();
        self.delayed.retain(|d| {
            if d.at <= clock {
                due.push((d.id, d.target));
                false
            } else {
                true
            }
        });
        for (id, target) in due {
            self.motion.set_target(id, target);
            if let Some(Some(track)) = self.tracks.get_mut(id as usize) {
                track.live = true;
            }
        }

        let active = self.motion.advance(dt);
        let mut finished = Vec::new();
        for (slot, track) in self.tracks.iter_mut().enumerate() {
            let Some(track) = track else { continue };
            if !track.live {
                continue;
            }
            let id = slot as u32;
            (track.apply)(self.motion.value(id));
            if !self.motion.is_active(id) {
                track.live = false;
                if track.once {
                    finished.push(id);
                }
            }
        }
        for id in finished {
            self.release(id);
        }
        active || !self.delayed.is_empty()
    }
}

/// Springs an element in: up 14 px, out of a slight blur.
pub fn rise(anim: &mut Anim, element: HtmlElement, delay: f64) {
    anim.once(0.0, 1.0, "default", delay, move |v| {
        dom::style(&element, "opacity", &format!("{:.3}", v.clamp(0.0, 1.0)));
        if v > 0.995 {
            // Back to the stylesheet, so a hover may move it.
            dom::style(&element, "transform", "");
            dom::style(&element, "filter", "");
        } else {
            dom::style(
                &element,
                "transform",
                &format!("translateY({:.2}px)", (1.0 - v) * 14.0),
            );
            dom::style(
                &element,
                "filter",
                &format!("blur({:.2}px)", ((1.0 - v) * 4.0).max(0.0)),
            );
        }
    });
}

/// A number that rolls to its new value.
pub fn number_spring(anim: &mut Anim, id: &str) -> u32 {
    let element = dom::id(id);
    anim.spring(0.0, "default", move |v| {
        let v = v.max(0.0);
        let digits = if v < 100.0 { 1 } else { 0 };
        dom::text(&element, &format!("{v:.digits$}"));
    })
}

/// A meter fill, slid into its track so its end keeps its shape and nothing
/// is laid out again.
pub fn bar_spring(anim: &mut Anim, fill: HtmlElement) -> u32 {
    anim.spring(0.0, "default", move |v| {
        dom::style(
            &fill,
            "transform",
            &format!("translateX({:.2}%)", (v.clamp(0.0, 1.0) - 1.0) * 100.0),
        )
    })
}

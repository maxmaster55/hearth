//! Material Mascot on a canvas.
//!
//! The character, its states and its animation are the `mascot-core` crate
//! (github.com/maxmaster55/material-mascot): a pure function from state and
//! time to pixels. This module gives it a canvas, the page's colours and a
//! clock, and adds "show this for a moment, then settle".

use mascot_core::{Palette, Rgb, Style};
use wasm_bindgen::{Clamped, JsCast};
use web_sys::{CanvasRenderingContext2d, Element, HtmlCanvasElement, ImageData};

pub use mascot_core::State;

use crate::dom;

/// Frames painted per second. The mascot moves slowly; this is plenty.
const FPS: f64 = 30.0;
/// The largest canvas side, in device pixels.
const MAX_SIDE: u32 = 320;
/// Side of a still mascot in a list, in device pixels.
const STILL_SIDE: u32 = 76;

/// A CSS colour such as `#6a3fc4`, as the renderer's colour.
fn parse_hex(text: &str) -> Option<Rgb> {
    let hex = text.trim().strip_prefix('#')?;
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(Rgb::hex(value)),
        // `#abc` is `#aabbcc`.
        3 => {
            let wide = |n: u32| (n & 0xf) * 0x11;
            Some(Rgb(
                wide(value >> 8) as u8,
                wide(value >> 4) as u8,
                wide(value) as u8,
            ))
        }
        _ => None,
    }
}

/// One of the page's colours, by its CSS variable.
fn page_colour(name: &str, fallback: u32) -> Rgb {
    let root = dom::doc().document_element().expect("has a root");
    dom::window()
        .get_computed_style(&root)
        .ok()
        .flatten()
        .and_then(|style| style.get_property_value(name).ok())
        .and_then(|value| parse_hex(&value))
        .unwrap_or(Rgb::hex(fallback))
}

/// The mascot in the page's colours: the body takes the primary colour and
/// the eyes the colour meant for text on it, so they read in every theme.
fn style(still: bool) -> Style {
    Style {
        palette: Palette::from_body(page_colour("--p", 0x6a3fc4), page_colour("--onp", 0xffffff)),
        life: !still,
        ..Style::DEFAULT
    }
}

fn paint(
    canvas: &HtmlCanvasElement,
    mascot: &mascot_core::Mascot,
    now_ms: u64,
    style: &Style,
    buf: &mut Vec<u8>,
) {
    let side = canvas.width();
    buf.clear();
    buf.resize((side * side * 4) as usize, 0);
    mascot.render_rgba8888(now_ms, side, style, buf);
    let context = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|context| context.dyn_into::<CanvasRenderingContext2d>().ok());
    let image = ImageData::new_with_u8_clamped_array_and_sh(Clamped(buf), side, side);
    if let (Some(context), Ok(image)) = (context, image) {
        let _ = context.put_image_data(&image, 0.0, 0.0);
    }
}

/// Markup for a mascot that does not move, for lists where each row shows
/// the state that fits it. Call [`paint_stills`] once it is in the page.
pub fn still(state: State) -> String {
    format!(
        r#"<canvas class="mascot-still" data-mascot="{}" width="{STILL_SIDE}" height="{STILL_SIDE}" aria-hidden="true"></canvas>"#,
        state.name()
    )
}

/// Paints every still mascot under `root` that has not been painted yet.
pub fn paint_stills(root: &Element) {
    let Ok(nodes) = root.query_selector_all("canvas[data-mascot]:not([data-painted])") else {
        return;
    };
    let style = style(true);
    let mut buf = Vec::new();
    for i in 0..nodes.length() {
        let Some(canvas) = nodes
            .item(i)
            .and_then(|node| node.dyn_into::<HtmlCanvasElement>().ok())
        else {
            continue;
        };
        let state = canvas
            .get_attribute("data-mascot")
            .and_then(|name| State::from_name(&name))
            .unwrap_or(State::Idle);
        // Size the backing store to the canvas's real displayed size times
        // the device pixel ratio. Without this the still is painted at a
        // fixed STILL_SIDE and the CSS stretches it up (the 220px overview
        // mascot from a 76px image), which looks pixelated on HiDPI screens.
        let ratio = dom::window().device_pixel_ratio().clamp(1.0, 3.0);
        let rect = canvas.get_bounding_client_rect();
        let css = rect.width().max(rect.height());
        let side = if css > 0.0 {
            ((css * ratio).round() as u32).clamp(STILL_SIDE, 512)
        } else {
            STILL_SIDE
        };
        if canvas.width() != side {
            canvas.set_width(side);
            canvas.set_height(side);
        }
        // A moment into the state, where its pose has settled.
        paint(
            &canvas,
            &mascot_core::Mascot::new(state),
            1200,
            &style,
            &mut buf,
        );
        dom::attr(&canvas, "data-painted", "");
    }
}

/// The live mascot inside one element.
pub struct Mascot {
    core: mascot_core::Mascot,
    canvas: HtmlCanvasElement,
    buf: Vec<u8>,
    style: Style,
    still: bool,
    clock_ms: f64,
    painted_ms: f64,
    /// When the page's colour was last read; themes can change under us.
    styled_ms: f64,
    /// Where to go once a passing state (a pop, a smile) has been shown.
    after: Option<(f64, State)>,
}

impl Mascot {
    /// Puts the mascot's canvas inside `host`. With `still`, it holds each
    /// pose without blinking or looking around.
    pub fn mount(host: &Element, state: State, still: bool) -> Mascot {
        let canvas: HtmlCanvasElement = dom::doc()
            .create_element("canvas")
            .expect("valid tag")
            .unchecked_into();
        let ratio = dom::window().device_pixel_ratio().clamp(1.0, 2.0);
        let side = ((host.client_width().max(96) as f64 * ratio) as u32).min(MAX_SIDE);
        canvas.set_width(side);
        canvas.set_height(side);
        dom::attr(&canvas, "aria-hidden", "true");
        host.set_inner_html("");
        let _ = host.append_child(&canvas);
        let mut mascot = Mascot {
            core: mascot_core::Mascot::new(state),
            canvas,
            buf: Vec::new(),
            style: style(still),
            still,
            clock_ms: 0.0,
            painted_ms: f64::MIN,
            styled_ms: 0.0,
            after: None,
        };
        mascot.draw();
        mascot
    }

    pub fn state(&self) -> State {
        self.core.state()
    }

    /// Morphs to `state` and stays there.
    pub fn set(&mut self, state: State) {
        self.after = None;
        self.enter(state);
    }

    /// Shows `state` for `seconds`, then settles into `then`.
    pub fn flash(&mut self, state: State, seconds: f64, then: State) {
        self.after = Some((self.clock_ms + seconds * 1000.0, then));
        self.enter(state);
    }

    /// Changes what a passing state settles into, or the state itself.
    pub fn rest(&mut self, state: State) {
        match &mut self.after {
            Some((_, then)) => *then = state,
            None => self.enter(state),
        }
    }

    fn enter(&mut self, state: State) {
        self.core.set_state(state, self.clock_ms as u64);
        crate::frame::kick();
    }

    /// Advances by `dt` seconds and repaints when a frame is due. Call it
    /// every animation frame the mascot is on screen.
    pub fn tick(&mut self, dt: f64) {
        self.clock_ms += dt * 1000.0;
        if let Some((at, then)) = self.after {
            if self.clock_ms >= at {
                self.after = None;
                self.enter(then);
            }
        }
        if self.clock_ms - self.painted_ms >= 1000.0 / FPS {
            self.draw();
        }
    }

    fn draw(&mut self) {
        if self.clock_ms - self.styled_ms >= 500.0 || self.painted_ms == f64::MIN {
            self.styled_ms = self.clock_ms;
            self.style = style(self.still);
        }
        self.painted_ms = self.clock_ms;
        paint(
            &self.canvas,
            &self.core,
            self.clock_ms as u64,
            &self.style,
            &mut self.buf,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_colours_are_read() {
        assert_eq!(parse_hex(" #6a3fc4 "), Some(Rgb(0x6a, 0x3f, 0xc4)));
        assert_eq!(parse_hex("#abc"), Some(Rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(parse_hex("rgb(1, 2, 3)"), None);
    }

    #[test]
    fn every_state_this_module_names_exists_in_the_library() {
        for name in [
            "idle",
            "listening",
            "thinking",
            "working",
            "responding",
            "alert",
            "notify",
            "happy",
            "confused",
            "sleepy",
        ] {
            assert!(State::from_name(name).is_some(), "{name}");
        }
    }
}

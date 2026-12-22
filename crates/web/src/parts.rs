//! The instruments: the CPU dial, LED meters, the wavy storage bar and the
//! orb that turns while something works. Each is drawn once and then only
//! has attributes changed. Colours come from the stylesheet, so every theme
//! has its own.

use std::cell::Cell;
use std::f64::consts::TAU;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d, Element, HtmlCanvasElement};

use crate::dom;

const DIAL_STEPS: usize = 40;
pub(crate) const LEDS: usize = 24;
const GAUGE_STEPS: usize = 20;
/// Most cores drawn one by one; a bigger machine is averaged into this many.
const CORE_COLUMNS: usize = 16;
/// The wave and the orb repaint this often, in seconds.
const REPAINT: f64 = 1.0 / 30.0;

/// Angle of a reading on the dial: 270 degrees, from bottom left to bottom right.
fn dial_angle(fraction: f64) -> f64 {
    (135.0 + 270.0 * fraction).to_radians()
}

fn children(host: &Element) -> Vec<Element> {
    let list = host.children();
    (0..list.length()).filter_map(|i| list.item(i)).collect()
}

/// Marks the first `count` of `lights` as lit, touching only what changes.
fn light(lights: &[Element], lit: &mut usize, count: usize) {
    let (from, to) = (count.min(*lit), count.max(*lit));
    for item in &lights[from..to] {
        dom::toggle_class(item, "on", count > *lit);
    }
    *lit = count;
}

/// Draws the dial in `host`. Returns what moves it to a percentage.
pub(crate) fn dial(host: &Element) -> impl FnMut(f64) {
    let mut ticks = String::new();
    for i in 0..=DIAL_STEPS {
        let (sin, cos) = dial_angle(i as f64 / DIAL_STEPS as f64).sin_cos();
        let (inner, class) = if i % 5 == 0 {
            (70.0, "major")
        } else {
            (76.0, "")
        };
        ticks.push_str(&format!(
            r#"<line class="{class}" x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}"/>"#,
            100.0 + inner * cos,
            100.0 + inner * sin,
            100.0 + 88.0 * cos,
            100.0 + 88.0 * sin,
        ));
    }
    host.set_inner_html(&format!(
        r#"<svg viewBox="0 0 200 172"><g class="ticks">{ticks}</g><circle class="face" cx="100" cy="100" r="50"/><line class="needle" x1="100" y1="100" x2="100" y2="58"/><circle class="hub" cx="100" cy="100" r="7"/></svg>"#
    ));
    let find = |selector: &str| {
        host.query_selector(selector)
            .ok()
            .flatten()
            .expect("just drawn")
    };
    let ticks = children(&find(".ticks"));
    let needle = find(".needle");
    let mut lit = 0;
    move |percent| {
        let fraction = (percent / 100.0).clamp(0.0, 1.0);
        let (sin, cos) = dial_angle(fraction).sin_cos();
        dom::attr(&needle, "x2", &format!("{:.2}", 100.0 + 42.0 * cos));
        dom::attr(&needle, "y2", &format!("{:.2}", 100.0 + 42.0 * sin));
        // The first tick is the zero mark: always lit.
        light(
            &ticks,
            &mut lit,
            (fraction * DIAL_STEPS as f64).floor() as usize + 1,
        );
    }
}

/// Fills `host` with a row of lights. Returns what lights a fraction of them.
pub(crate) fn leds(host: &Element) -> impl FnMut(f64) {
    host.set_inner_html(&"<i></i>".repeat(LEDS));
    let lights = children(host);
    let mut lit = 0;
    move |fraction| {
        let count = (fraction.clamp(0.0, 1.0) * LEDS as f64).round() as usize;
        light(&lights, &mut lit, count);
    }
}

/// Fills `host` with a scale. Returns what points at a value from 0 to 100.
pub(crate) fn gauge(host: &Element) -> impl FnMut(f64) {
    host.set_inner_html(&"<i></i>".repeat(GAUGE_STEPS + 1));
    let marks = children(host);
    let mut at = usize::MAX;
    move |value| {
        let next = ((value / 100.0).clamp(0.0, 1.0) * GAUGE_STEPS as f64).round() as usize;
        if next != at {
            if let Some(old) = marks.get(at) {
                dom::toggle_class(old, "on", false);
            }
            dom::toggle_class(&marks[next], "on", true);
            at = next;
        }
    }
}

/// One figure per column: the cores, averaged in groups on a big machine.
fn columns(load: &[f32]) -> Vec<f32> {
    let group = load.len().div_ceil(CORE_COLUMNS).max(1);
    load.chunks(group)
        .map(|cores| cores.iter().sum::<f32>() / cores.len() as f32)
        .collect()
}

/// Markup for the load of each core, as columns of ten lights.
pub(crate) fn cores(load: &[f32]) -> String {
    let columns = columns(load);
    if columns.is_empty() {
        return String::new();
    }
    let mut lights = String::new();
    for (column, load) in columns.iter().enumerate() {
        let lit = (load.clamp(0.0, 100.0) / 10.0).round() as usize;
        for row in 0..10 {
            lights.push_str(&format!(
                r#"<rect{} x="{}" y="{:.1}" width="18" height="4" rx="2"/>"#,
                if row < lit { r#" class="on""# } else { "" },
                column * 26,
                60.0 - row as f64 * 6.6,
            ));
        }
    }
    format!(
        r#"<svg viewBox="0 0 {} 64">{lights}</svg>"#,
        columns.len() * 26 - 8
    )
}

/// How full a disk is, as a wave that drifts along.
pub(crate) struct Wave {
    path: Element,
    track: Element,
    fraction: Rc<Cell<f64>>,
    clock: f64,
    drawn: Option<(f64, f64)>,
}

impl Wave {
    /// Draws in `host`. The second value sets how full it is, from 0 to 1.
    pub(crate) fn new(host: &Element) -> (Wave, impl FnMut(f64)) {
        host.set_inner_html(r#"<svg viewBox="0 0 300 24"><path/><line y1="12" y2="12" x2="296"/><circle cx="296" cy="12" r="2.5"/></svg>"#);
        let find = |tag: &str| host.query_selector(tag).ok().flatten().expect("just drawn");
        let fraction = Rc::new(Cell::new(0.0));
        let wave = Wave {
            path: find("path"),
            track: find("line"),
            fraction: fraction.clone(),
            clock: 0.0,
            drawn: None,
        };
        (wave, move |v: f64| {
            // A NaN would never reach the end of the wave.
            fraction.set(if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            })
        })
    }

    /// Moves the wave on. With `still` it keeps its shape and only follows
    /// the figure.
    pub(crate) fn tick(&mut self, dt: f64, still: bool) {
        self.clock += dt;
        let fraction = self.fraction.get();
        if let Some((at, shown)) = self.drawn {
            let due = !still && self.clock - at >= REPAINT;
            if !due && (shown - fraction).abs() < 1e-4 {
                return;
            }
        }
        self.drawn = Some((self.clock, fraction));
        let phase = if still { 0.0 } else { self.clock * 4.0 };
        dom::attr(&self.path, "d", &wave_path(fraction, phase));
        let from = (wave_end(fraction) + 8.0).min(296.0);
        dom::attr(&self.track, "x1", &format!("{from:.1}"));
    }
}

fn wave_end(fraction: f64) -> f64 {
    2.0 + 294.0 * fraction
}

fn wave_path(fraction: f64, phase: f64) -> String {
    let end = wave_end(fraction);
    let mut path = String::new();
    let mut x = 2.0;
    loop {
        let y = 12.0 + 3.2 * (x / 5.5 - phase).sin();
        path.push_str(&format!(
            "{}{x:.1} {y:.1}",
            if path.is_empty() { 'M' } else { 'L' }
        ));
        if x >= end {
            return path;
        }
        x = (x + 3.0).min(end);
    }
}

/// A turning sphere of dots: something is working. Its near dots take the
/// canvas's own colour, the far ones its parent's.
pub(crate) struct Orb {
    canvas: HtmlCanvasElement,
    points: Vec<[f64; 3]>,
    clock: f64,
    painted: f64,
}

impl Orb {
    pub(crate) fn mount(host: &Element) -> Orb {
        let canvas: HtmlCanvasElement = dom::el("canvas", "").unchecked_into();
        host.set_inner_html("");
        let _ = host.append_child(&canvas);
        Orb {
            canvas,
            points: sphere(),
            clock: 0.0,
            painted: f64::MIN,
        }
    }

    pub(crate) fn tick(&mut self, dt: f64, still: bool) {
        self.clock += dt;
        if self.clock - self.painted < if still { 0.5 } else { REPAINT } {
            return;
        }
        self.painted = self.clock;
        let side = self.canvas.get_bounding_client_rect().width()
            * dom::window().device_pixel_ratio().clamp(1.0, 3.0);
        let context = self
            .canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|c| c.dyn_into::<CanvasRenderingContext2d>().ok());
        let Some(context) = context.filter(|_| side >= 1.0) else {
            return;
        };
        let pixels = side.round() as u32;
        if self.canvas.width() != pixels {
            self.canvas.set_width(pixels);
            self.canvas.set_height(pixels);
        }
        context.clear_rect(0.0, 0.0, side, side);
        let colour = |of: Option<Element>| {
            of.and_then(|e| dom::window().get_computed_style(&e).ok().flatten())
                .and_then(|style| style.get_property_value("color").ok())
                .unwrap_or_default()
        };
        let near = colour(Some(self.canvas.clone().into()));
        let far = colour(self.canvas.parent_element());
        let spin = if still { 0.5 } else { self.clock * 1.2 };
        for [x, y, z] in project(&self.points, spin, 0.38) {
            let depth = (z + 1.0) / 2.0;
            context.set_global_alpha(0.15 + 0.85 * depth);
            context.set_fill_style_str(if depth > 0.6 { &near } else { &far });
            context.begin_path();
            let radius = (0.012 + 0.03 * depth) * side;
            let _ = context.arc(
                (0.5 + x * 0.44) * side,
                (0.5 + y * 0.44) * side,
                radius,
                0.0,
                TAU,
            );
            context.fill();
        }
    }
}

/// Dots on the parallels of a unit sphere.
fn sphere() -> Vec<[f64; 3]> {
    let mut points = Vec::new();
    for ring in 1..7 {
        let polar = ring as f64 / 7.0 * TAU / 2.0;
        let count = (14.0 * polar.sin()).round() as usize;
        for i in 0..count {
            let (sin, cos) = (i as f64 / count as f64 * TAU).sin_cos();
            points.push([polar.sin() * cos, polar.cos(), polar.sin() * sin]);
        }
    }
    points
}

/// Turns `points` and tips them towards the viewer, farthest first.
fn project(points: &[[f64; 3]], spin: f64, tilt: f64) -> Vec<[f64; 3]> {
    let ((ss, cs), (st, ct)) = (spin.sin_cos(), tilt.sin_cos());
    let mut turned: Vec<[f64; 3]> = points
        .iter()
        .map(|&[x, y, z]| {
            let (x, z) = (x * cs + z * ss, z * cs - x * ss);
            [x, y * ct - z * st, y * st + z * ct]
        })
        .collect();
    turned.sort_by(|a, b| a[2].total_cmp(&b[2]));
    turned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dial_runs_from_bottom_left_to_bottom_right() {
        let (sin, cos) = dial_angle(0.0).sin_cos();
        assert!(sin > 0.7 && cos < -0.7);
        let (sin, cos) = dial_angle(1.0).sin_cos();
        assert!(sin > 0.7 && cos > 0.7);
        assert!((dial_angle(0.5).sin() + 1.0).abs() < 1e-9);
    }

    #[test]
    fn many_cores_are_averaged_into_a_few_columns() {
        assert!(columns(&[]).is_empty());
        assert_eq!(columns(&[10.0, 90.0]), [10.0, 90.0]);
        assert_eq!(columns(&[0.0, 100.0].repeat(16)), [50.0; 16]);
        assert!(columns(&[1.0; 100]).len() <= CORE_COLUMNS);
    }

    #[test]
    fn core_lights_match_the_load() {
        assert_eq!(cores(&[]), "");
        assert_eq!(cores(&[0.0]).matches("class").count(), 0);
        assert_eq!(cores(&[50.0, 100.0]).matches("class").count(), 15);
        assert_eq!(cores(&[250.0]).matches("class").count(), 10);
    }

    #[test]
    fn the_wave_ends_at_the_figure() {
        assert!(wave_path(0.0, 0.0).starts_with("M2.0"));
        assert!(wave_path(0.5, 1.0).contains("L149.0 "));
        assert!(wave_path(1.0, 1.0).contains("L296.0 "));
    }

    #[test]
    fn the_orb_stays_a_unit_sphere() {
        let turned = project(&sphere(), 1.0, 0.38);
        assert!(turned.len() > 40);
        for [x, y, z] in &turned {
            assert!(((x * x + y * y + z * z).sqrt() - 1.0).abs() < 1e-9);
        }
        assert!(turned.windows(2).all(|pair| pair[0][2] <= pair[1][2]));
    }
}

//! The shapes avatars and the mascot are drawn with, and the morphs between
//! them. Outlines are polar curves sampled to points; `weave_geometry` finds
//! the point correspondence and interpolates.

use std::f64::consts::TAU;

use weave_geometry::{MorphPlan, Path, Point};

const SAMPLES: usize = 96;

fn polar(radius: impl Fn(f64) -> f64) -> Path {
    let points: Vec<Point> = (0..SAMPLES)
        .map(|i| {
            let angle = i as f64 / SAMPLES as f64 * TAU;
            let r = radius(angle);
            Point::new(r * angle.cos(), r * angle.sin())
        })
        .collect();
    Path::from_points(&points, true)
}

pub fn circle() -> Path {
    polar(|_| 1.0)
}

/// A circle with `lobes` soft bumps. `depth` is how far the valleys dip.
pub fn scallop(lobes: f64, depth: f64) -> Path {
    polar(|a| 1.0 - depth * (0.5 - 0.5 * (lobes * a).cos()))
}

/// A superellipse: a square with very round corners.
pub fn squircle() -> Path {
    polar(|a| 0.94 * (a.cos().abs().powi(4) + a.sin().abs().powi(4)).powf(-0.25))
}

/// The resting outline of the `index`-th app avatar.
pub fn avatar(index: usize) -> Path {
    match index % 4 {
        0 => circle(),
        1 => squircle(),
        2 => scallop(4.0, 0.2),
        _ => scallop(6.0, 0.12),
    }
}

/// What an avatar becomes under the pointer.
pub fn cookie() -> Path {
    scallop(8.0, 0.13)
}

/// A morph between two outlines, ready to sample each frame.
pub struct Morph {
    plan: Option<MorphPlan>,
    rest: String,
}

impl Morph {
    pub fn new(from: &Path, to: &Path) -> Self {
        let plan = MorphPlan::build_with_samples(from, to, SAMPLES);
        let rest = match &plan {
            Some(plan) => points_attr(&plan.points(0.0)),
            None => String::new(),
        };
        Morph { plan, rest }
    }

    /// The `points` attribute of a polygon at `progress` (0 is `from`), in
    /// the unit box. The plan holds progress to 0..1, so a spring's
    /// overshoot shows in the rotation that goes with it, not the outline.
    pub fn points(&self, progress: f64) -> String {
        match &self.plan {
            Some(plan) => points_attr(&plan.points(progress)),
            None => self.rest.clone(),
        }
    }
}

fn points_attr(points: &[Point]) -> String {
    let mut out = String::with_capacity(points.len() * 14);
    for p in points {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("{:.3},{:.3}", p.x, p.y));
    }
    out
}

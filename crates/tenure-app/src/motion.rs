//! Motion as behaviour: damped springs that can be retargeted at any moment.
//!
//! Every animated value in the interface is a [`Spring`] held in [`Motion`], keyed by an id.
//! A spring has no duration. It is described the way a designer thinks about it — a *damping
//! ratio* (1.0 settles without overshoot, lower bounces) and a *response* (roughly how long it
//! takes to get there, in seconds) — and it is integrated analytically, so a long or uneven
//! frame cannot make it unstable.
//!
//! Retargeting keeps the current value **and velocity**: a tab indicator sent somewhere else
//! mid-flight bends toward the new place instead of restarting. That is what makes the
//! interface interruptible. See DESIGN.md §6 for which parameters go where.

use std::collections::HashMap;
use std::fmt::Debug;
use std::hash::Hash;

use egui::Id;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    /// 1.0 is critically damped: no overshoot. Below 1.0 overshoots and settles.
    pub damping: f32,
    /// Seconds. Lower is snappier.
    pub response: f32,
    /// Moves something across the screen (as opposed to a fade or tint). Spatial springs jump
    /// straight to their target when the user has asked for reduced motion.
    pub spatial: bool,
}

impl SpringParams {
    pub const fn new(damping: f32, response: f32) -> Self {
        SpringParams { damping, response, spatial: true }
    }
    pub const fn fade(response: f32) -> Self {
        SpringParams { damping: 1.0, response, spatial: false }
    }
}

/// Selection pills, tab indicators, hover and press: quick, no overshoot.
pub const SNAPPY: SpringParams = SpringParams::new(1.0, 0.28);
/// Things changing size or place in the layout.
pub const LAYOUT: SpringParams = SpringParams::new(1.0, 0.40);
/// The inspector sheet and toasts arriving: a touch of life.
pub const SHEET: SpringParams = SpringParams::new(0.86, 0.34);
/// Acknowledging a drop. The one place that carries momentum, so the one place that bounces.
pub const DROP: SpringParams = SpringParams::new(0.72, 0.40);
/// Tints and opacity.
pub const FADE: SpringParams = SpringParams::fade(0.22);
/// Progress bars: slow enough to read as steady.
pub const PROGRESS: SpringParams = SpringParams::new(1.0, 0.60);

#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl Spring {
    pub fn at(value: f32) -> Self {
        Spring { value, velocity: 0.0, target: value }
    }

    pub fn settled(&self) -> bool {
        (self.value - self.target).abs() < 0.001 && self.velocity.abs() < 0.01
    }

    /// Advance by `dt` seconds. Exact for any `dt`.
    pub fn step(&mut self, dt: f32, p: SpringParams) {
        if self.settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return;
        }
        let omega = std::f32::consts::TAU / p.response.max(0.01);
        let zeta = p.damping.clamp(0.05, 1.0);
        let x0 = self.value - self.target;
        let v0 = self.velocity;
        let (x, v) = if zeta >= 0.999 {
            let c2 = v0 + omega * x0;
            let e = (-omega * dt).exp();
            ((x0 + c2 * dt) * e, (c2 - omega * (x0 + c2 * dt)) * e)
        } else {
            let wd = omega * (1.0 - zeta * zeta).sqrt();
            let c2 = (v0 + zeta * omega * x0) / wd;
            let e = (-zeta * omega * dt).exp();
            let (s, c) = (wd * dt).sin_cos();
            let x = e * (x0 * c + c2 * s);
            let v = e * ((c2 * wd - zeta * omega * x0) * c - (x0 * wd + zeta * omega * c2) * s);
            (x, v)
        };
        self.value = self.target + x;
        self.velocity = v;
    }
}

#[derive(Default)]
pub struct Motion {
    springs: HashMap<Id, (Spring, u64)>,
    frame: u64,
    dt: f32,
    moving: bool,
    /// The user (or Windows' "Show animations" setting) asked for less motion.
    pub reduce: bool,
}

impl Motion {
    /// Call once at the top of every frame.
    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.05);
        self.frame += 1;
        self.moving = false;
        // Springs nobody asked about for a while belonged to things that left the screen.
        if self.frame % 600 == 0 {
            let frame = self.frame;
            self.springs.retain(|_, (_, seen)| frame - *seen < 600);
        }
    }

    /// Call once at the end of every frame: keeps frames coming while anything is in motion.
    pub fn end_frame(&self, ctx: &egui::Context) {
        if self.moving {
            ctx.request_repaint();
        }
    }

    /// The current value of the spring `key`, heading for `target`. A spring first seen this
    /// frame starts at rest on its target.
    pub fn to(&mut self, key: impl Hash + Debug, target: f32, p: SpringParams) -> f32 {
        self.from(key, target, target, p)
    }

    /// As [`to`](Self::to), but a spring first seen this frame starts at `initial` — for things
    /// that arrive (a toast, a sheet, a newly listed instance).
    pub fn from(&mut self, key: impl Hash + Debug, initial: f32, target: f32, p: SpringParams) -> f32 {
        let id = Id::unique(key);
        let frame = self.frame;
        let (spring, seen) = self.springs.entry(id).or_insert_with(|| (Spring::at(initial), frame));
        if *seen == frame && spring.target == target {
            return spring.value; // already advanced this frame
        }
        *seen = frame;
        spring.target = target;
        if self.reduce && p.spatial {
            spring.value = target;
            spring.velocity = 0.0;
        } else {
            spring.step(self.dt, p);
        }
        if !spring.settled() {
            self.moving = true;
        }
        spring.value
    }

    /// Give a spring a push, in units per second. Used to acknowledge a drop.
    pub fn kick(&mut self, key: impl Hash + Debug, velocity: f32) {
        if self.reduce {
            return;
        }
        if let Some((spring, _)) = self.springs.get_mut(&Id::unique(key)) {
            spring.velocity += velocity;
            self.moving = true;
        }
    }

    /// Put a spring somewhere without animating (the first layout of a selection pill).
    pub fn set(&mut self, key: impl Hash + Debug, value: f32) {
        self.springs.insert(Id::unique(key), (Spring::at(value), self.frame));
    }

    pub fn known(&self, key: impl Hash + Debug) -> bool {
        self.springs.contains_key(&Id::unique(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(mut s: Spring, p: SpringParams, dt: f32, seconds: f32) -> (Spring, f32) {
        let mut peak = s.value;
        for _ in 0..(seconds / dt).round() as usize {
            s.step(dt, p);
            peak = peak.max(s.value);
        }
        (s, peak)
    }

    #[test]
    fn critically_damped_springs_arrive_without_overshoot() {
        let (s, peak) = run(Spring { value: 0.0, velocity: 0.0, target: 1.0 }, SNAPPY, 1.0 / 120.0, 1.0);
        assert!(s.settled(), "{s:?}");
        assert!(peak <= 1.0005, "overshot to {peak}");
    }

    #[test]
    fn underdamped_springs_overshoot_then_settle() {
        let (s, peak) = run(Spring { value: 0.0, velocity: 0.0, target: 1.0 }, DROP, 1.0 / 120.0, 2.0);
        assert!(s.settled());
        assert!(peak > 1.01 && peak < 1.2, "peak {peak}");
    }

    #[test]
    fn the_result_does_not_depend_on_the_frame_rate() {
        let start = Spring { value: 0.0, velocity: 3.0, target: 1.0 };
        let (a, _) = run(start, SHEET, 1.0 / 240.0, 0.25);
        let (b, _) = run(start, SHEET, 1.0 / 20.0, 0.25);
        assert!((a.value - b.value).abs() < 0.002, "{} vs {}", a.value, b.value);
        assert!((a.velocity - b.velocity).abs() < 0.02);
    }

    #[test]
    fn retargeting_keeps_velocity() {
        let mut s = Spring { value: 0.0, velocity: 0.0, target: 1.0 };
        for _ in 0..6 {
            s.step(1.0 / 60.0, SNAPPY);
        }
        let v = s.velocity;
        assert!(v > 0.5);
        s.target = -1.0; // reversed mid-flight
        s.step(1.0 / 600.0, SNAPPY);
        assert!(s.velocity > 0.0 && s.velocity < v, "velocity should bend, not jump: {} -> {}", v, s.velocity);
    }
}

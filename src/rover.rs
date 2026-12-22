//! The rover as a machine: terrain sensing, hazard avoidance, slope and power limits, wheel slip, falls.
//! Everything here is independent of radio and clocks; `sim` feeds it waypoints and time.

use crate::chaos::Chaos;
use crate::ground::Ground;
use crate::telemetry::{drive_power_w, BASE_LOAD_W, MAX_SPEED_MS};
use crate::terrain::{MAT_ICE, MAT_REGOLITH, MAT_ROCK, MAT_SAND};
use crate::util::*;

pub const MASS_KG: f64 = 3200.0;
pub const ARRIVE_M: f64 = 2.5;
const WHEEL_STEP_M: f64 = 0.45;
const STUCK_STEP_M: f64 = 0.8;
const DESCENT_LIMIT_DEG: f64 = 30.0;
const SIDE_LIMIT_DEG: f64 = 22.0;
const ROLLOVER_DEG: f64 = 38.0;
const GIVE_UP_S: f64 = 45.0;
/// Distance travelled between two looks at the terrain ahead.
const CHECK_M: f64 = 3.5;
/// Beyond this heading error the rover turns on the spot: it must not roll along the old heading, which was never checked.
const PIVOT_DEG: f64 = 30.0;

pub fn climb_limit_deg(mat: u8) -> f64 {
    match mat {
        MAT_SAND => 14.0,
        MAT_ICE => 12.0,
        MAT_ROCK => 28.0,
        _ => 24.0,
    }
}

pub fn rolling_resistance(mat: u8) -> f64 {
    match mat {
        MAT_SAND => 0.28,
        MAT_ICE => 0.10,
        MAT_ROCK => 0.07,
        _ => 0.12,
    }
}

fn traction(mat: u8) -> f64 {
    match mat {
        MAT_SAND => 0.35,
        MAT_ICE => 0.42,
        MAT_ROCK => 0.95,
        _ => 0.65,
    }
}

pub fn surface_label(mat: u8) -> &'static str {
    match mat {
        MAT_SAND => "loose sand",
        MAT_ICE => "ice",
        MAT_ROCK => "rock",
        MAT_REGOLITH => "regolith",
        _ => "ground",
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Clear,
    /// Passable at a reduced speed (factor 0..1).
    Slow(f64),
    Steep(f64),
    Obstacle,
    Tilt,
    Cliff,
}

impl Verdict {
    fn rank(self) -> u8 {
        match self {
            Verdict::Clear => 0,
            Verdict::Slow(_) => 1,
            Verdict::Steep(_) => 2,
            Verdict::Obstacle => 3,
            Verdict::Tilt => 4,
            Verdict::Cliff => 5,
        }
    }
    fn blocked(self) -> bool {
        self.rank() >= 2
    }
    fn is_hazard_to_perceive(self) -> bool {
        self.rank() >= 3
    }
    fn describe(self) -> &'static str {
        match self {
            Verdict::Steep(_) => "SLOPE TOO STEEP",
            Verdict::Obstacle => "OBSTACLE TOO BIG",
            Verdict::Tilt => "SIDE SLOPE TOO STEEP",
            Verdict::Cliff => "DROP-OFF AHEAD",
            _ => "OK",
        }
    }
}

/// What the wheels feel at one place, looking along a heading.
#[derive(Clone, Copy, Debug)]
pub struct Probe {
    pub h: f64,
    /// Rise over run along the heading (positive = ground rises ahead).
    pub along: f64,
    /// Rise over run to the left of the heading.
    pub across: f64,
    /// Largest height change between neighbouring wheel positions, either direction.
    pub step: f64,
    /// Largest rise only: what a wheel has to climb over.
    pub rise: f64,
}

pub fn probe(g: &dyn Ground, x: f64, y: f64, heading: f64) -> Probe {
    let (s, c) = heading.sin_cos();
    let at = |a: f64, l: f64| g.height(x + s * a - c * l, y + c * a + s * l) as f64;
    let h0 = at(0.0, 0.0);
    let (hf, hb) = (at(2.0, 0.0), at(-2.0, 0.0));
    let (hl, hr) = (at(0.0, 1.5), at(0.0, -1.5));
    let (h1, h2, h3) = (at(0.7, 0.0), at(1.4, 0.0), at(2.1, 0.0));
    let step = (h1 - h0).abs().max((h2 - h1).abs()).max((h3 - h2).abs());
    let rise = (h1 - h0).max(h2 - h1).max(h3 - h2).max(0.0);
    Probe { h: h0, along: (hf - hb) / 4.0, across: (hl - hr) / 3.0, step, rise }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DriveOutcome {
    Driving,
    Arrived,
    Aborted(String),
    Died(String),
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    /// Heading offset chosen to avoid something, radians.
    pub offset: f64,
    pub since_check: f64,
    pub missed: bool,
    pub fresh: bool,
}

impl Default for Plan {
    fn default() -> Self {
        Plan { offset: 0.0, since_check: CHECK_M, missed: false, fresh: true }
    }
}

#[derive(Clone, Debug)]
pub struct Rover {
    pub x: f64,
    pub y: f64,
    /// Radians clockwise from north.
    pub heading: f64,
    pub speed: f64,
    pub odometer: f64,
    /// 0..100.
    pub health: f64,
    pub dead: Option<String>,
    pub pitch: f64,
    pub roll: f64,
    /// Steepest slope under the wheels, degrees.
    pub slope: f64,
    pub z: f64,
    pub mat: u8,
    pub struggle: f64,
    pub power_use_w: f64,
    pub plan: Plan,
}

pub struct DriveCtx<'a> {
    pub ground: &'a dyn Ground,
    pub chaos: &'a Chaos,
    /// RTG electric output now, watts.
    pub rtg_w: f64,
    /// Distance at which the stereo cameras and lidar still see hazards, metres.
    pub sensing_m: f64,
}

impl Rover {
    pub fn new(g: &dyn Ground, x: f64, y: f64, heading_deg: f64) -> Rover {
        let mut r = Rover {
            x,
            y,
            heading: heading_deg * DEG,
            speed: 0.0,
            odometer: 0.0,
            health: 100.0,
            dead: None,
            pitch: 0.0,
            roll: 0.0,
            slope: 0.0,
            z: 0.0,
            mat: MAT_REGOLITH,
            struggle: 0.0,
            power_use_w: BASE_LOAD_W,
            plan: Plan::default(),
        };
        r.settle(g);
        r
    }

    /// Reads height, attitude and surface class under the wheels.
    pub fn settle(&mut self, g: &dyn Ground) {
        let p = probe(g, self.x, self.y, self.heading);
        self.z = p.h;
        self.pitch = p.along.atan() / DEG;
        self.roll = p.across.atan() / DEG;
        self.slope = p.along.hypot(p.across).atan() / DEG;
        self.mat = g.material(self.x, self.y);
    }

    fn lf(chaos: &Chaos) -> f64 {
        let l = chaos.level() as f64;
        if l <= 0.0 {
            0.0
        } else if l <= 1.0 {
            l
        } else {
            1.0 + 2.0 * (l - 1.0)
        }
    }

    /// Does the rover's perception miss a hazard at this place? Fixed per place (a blind spot), never at level 0.
    fn misses(&self, ctx: &DriveCtx, hx: f64, hy: f64) -> bool {
        let p = 0.045 * Self::lf(ctx.chaos);
        if p <= 0.0 {
            return false;
        }
        (ctx.chaos.draw((hx / 8.0).floor() as i64, (hy / 8.0).floor() as i64, 0xFA11) as f64) < p
    }

    /// Verdict for the path ahead along `heading`, looking `look` metres.
    fn assess(&self, g: &dyn Ground, heading: f64, look: f64, mat: u8) -> (Verdict, f64) {
        let (s, c) = heading.sin_cos();
        let limit = climb_limit_deg(mat);
        let mut worst = Verdict::Clear;
        let mut at = 0.0;
        let mut d = 1.5;
        let mut prev_h = probe(g, self.x, self.y, heading).h;
        while d <= look {
            let (px, py) = (self.x + s * d, self.y + c * d);
            let p = probe(g, px, py, heading);
            let up = p.along.atan() / DEG;
            let side = p.across.atan().abs() / DEG;
            let drop = prev_h - p.h;
            prev_h = p.h;
            let v = if drop > 1.0 || -up > DESCENT_LIMIT_DEG {
                Verdict::Cliff
            } else if side > SIDE_LIMIT_DEG {
                Verdict::Tilt
            } else if p.step > WHEEL_STEP_M {
                Verdict::Obstacle
            } else if up > limit {
                Verdict::Steep(up)
            } else {
                let mut f = 1.0;
                if up > 0.0 {
                    f = (1.0 - (up / limit).powi(2)).clamp(0.15, 1.0);
                } else if -up > 10.0 {
                    f = (1.0 - (-up - 10.0) / 22.0).clamp(0.3, 1.0);
                }
                f *= (1.0 - p.step / 0.6).clamp(0.3, 1.0);
                if f < 0.97 {
                    Verdict::Slow(f)
                } else {
                    Verdict::Clear
                }
            };
            if v.rank() > worst.rank() || (v.rank() == worst.rank() && matches!(v, Verdict::Slow(f) if matches!(worst, Verdict::Slow(w) if f < w))) {
                worst = v;
                at = d;
            }
            d += 1.5;
        }
        (worst, at)
    }

    /// Highest speed from which the rover can still stop inside its sensing range.
    pub fn safe_speed(sensing_m: f64, mat: u8, slope_down_deg: f64) -> f64 {
        let a = 1.5 * traction(mat) - MARS_G * slope_down_deg.max(0.0).to_radians().sin() * 0.5;
        (2.0 * a.max(0.25) * sensing_m).sqrt().min(MAX_SPEED_MS)
    }

    pub fn coast(&mut self, dt: f64) {
        self.speed = (self.speed - 2.0 * dt).max(0.0);
        self.struggle = (self.struggle - dt).max(0.0);
        self.power_use_w = BASE_LOAD_W;
    }

    /// Stops moving at once (command cancelled, STOP).
    pub fn halt(&mut self) {
        self.speed = 0.0;
        self.plan = Plan::default();
        self.struggle = 0.0;
        self.power_use_w = BASE_LOAD_W;
    }

    fn die(&mut self, why: &str) -> DriveOutcome {
        self.dead = Some(why.to_string());
        self.speed = 0.0;
        self.health = 0.0;
        self.power_use_w = BASE_LOAD_W;
        DriveOutcome::Died(why.to_string())
    }

    /// One step of driving towards a target; `cmd_speed` is the operator's speed limit (m/s).
    pub fn drive_step(&mut self, dt: f64, target: (f64, f64), cmd_speed: f64, ctx: &DriveCtx) -> DriveOutcome {
        if self.dead.is_some() {
            return DriveOutcome::Died(self.dead.clone().unwrap_or_default());
        }
        let g = ctx.ground;
        let (dx, dy) = (target.0 - self.x, target.1 - self.y);
        let dist = dx.hypot(dy);
        if dist < ARRIVE_M {
            self.halt();
            return DriveOutcome::Arrived;
        }
        let bearing = dx.atan2(dy);

        // look at the terrain ahead every few metres
        self.plan.since_check += self.speed * dt;
        if self.plan.fresh || self.plan.since_check >= CHECK_M {
            self.plan.since_check = 0.0;
            self.plan.fresh = false;
            if let Some(out) = self.decide(ctx, bearing, dist) {
                return out;
            }
        }

        // steer
        let want = bearing + self.plan.offset;
        let err = wrap_pi(want - self.heading);
        let turn = (35.0 * DEG * dt).min(err.abs());
        self.heading = wrap_pi(self.heading + turn * err.signum());

        // speed limits
        let (s, c) = self.heading.sin_cos();
        let here = probe(g, self.x, self.y, self.heading);
        let mat = g.material(self.x, self.y);
        self.mat = mat;
        let limit = climb_limit_deg(mat);
        let up = here.along.atan() / DEG;
        let health_k = 0.4 + 0.6 * (self.health / 100.0).clamp(0.0, 1.0);
        let mut v_t = cmd_speed.min(MAX_SPEED_MS) * health_k;
        v_t = v_t.min(Self::safe_speed(ctx.sensing_m, mat, (-up).max(0.0)));
        if mat == MAT_SAND {
            v_t = v_t.min(3.6);
        }
        let slow = if up > 0.0 { (1.0 - (up / limit).powi(2)).clamp(0.0, 1.0) } else if -up > 10.0 { (1.0 - (-up - 10.0) / 22.0).clamp(0.3, 1.0) } else { 1.0 };
        v_t *= slow * (1.0 - here.step / 0.6).clamp(0.3, 1.0);
        // power: what the RTGs leave after the base load
        let avail = (ctx.rtg_w - BASE_LOAD_W).max(500.0);
        let force = MASS_KG * MARS_G * (rolling_resistance(mat) * up.to_radians().cos() + up.to_radians().sin());
        if force > 1.0 {
            v_t = v_t.min(avail * 0.55 / force);
        }
        if err.abs() > PIVOT_DEG * DEG {
            v_t = 0.0;
        } else if err.abs() > 20.0 * DEG {
            v_t = v_t.min(0.8);
        }
        v_t = v_t.min(dist / 1.5 + 0.3);
        let climbing_too_steep = up > limit;
        if climbing_too_steep {
            v_t = 0.25;
        }
        let accel = if v_t > self.speed { 0.6 } else { 2.0 };
        self.speed += (v_t - self.speed).clamp(-accel * dt, accel * dt);

        // wheels slip when the climb is beyond the limit: no progress, and after a while the rover gives up
        if climbing_too_steep {
            self.struggle += dt * (1.0 + (up - limit) / 4.0);
            self.power_use_w = BASE_LOAD_W + drive_power_w(MASS_KG, 0.5, up, rolling_resistance(mat)).min(avail);
            if self.struggle >= GIVE_UP_S {
                self.halt();
                self.settle(g);
                return DriveOutcome::Aborted(format!("WHEELS SLIPPING ON {:.0}° SLOPE ({} LIMIT {:.0}°) - TRY ANOTHER WAY", up, surface_label(mat), limit));
            }
            return DriveOutcome::Driving;
        }
        self.struggle = (self.struggle - dt * 0.5).max(0.0);

        // move
        let step = self.speed * dt;
        let (nx, ny) = (self.x + s * step, self.y + c * step);
        let there = probe(g, nx, ny, self.heading);
        let drop = here.h - there.h;
        let down = (-there.along).atan() / DEG;
        let tip = there.across.atan().abs() / DEG;
        if step > 0.01 && (drop > 1.0 || (down > 38.0 && drop > 0.25 * step)) {
            return self.fall(ctx, nx, ny);
        }
        if tip > ROLLOVER_DEG {
            self.x = nx;
            self.y = ny;
            self.settle(g);
            return self.die("ROVER TIPPED OVER ON A STEEP SIDE SLOPE");
        }
        if there.rise > STUCK_STEP_M && step > 0.01 {
            self.halt();
            self.settle(g);
            return DriveOutcome::Aborted(format!("BLOCKED BY A {:.1} m OBSTACLE - TRY ANOTHER WAY", there.rise));
        }
        self.x = nx;
        self.y = ny;
        self.odometer += step;
        self.settle(g);
        let p_drive = drive_power_w(MASS_KG, self.speed, up, rolling_resistance(mat));
        self.power_use_w = BASE_LOAD_W + p_drive.min(avail);
        DriveOutcome::Driving
    }

    /// Looks ahead and picks a heading offset; returns an outcome when the command has to end.
    fn decide(&mut self, ctx: &DriveCtx, bearing: f64, dist: f64) -> Option<DriveOutcome> {
        let g = ctx.ground;
        let mat = g.material(self.x, self.y);
        // ground beyond the waypoint is never driven over: the rover stops ARRIVE_M short of it
        let look = (self.speed * 2.2 + 7.0).clamp(8.0, ctx.sensing_m.max(8.0)).min((dist - ARRIVE_M).max(3.0));
        let (v0, at0) = self.assess(g, bearing, look, mat);
        if !v0.blocked() {
            self.plan.offset = 0.0;
            self.plan.missed = false;
            return None;
        }
        // a hazard the perception does not see is driven into
        if v0.is_hazard_to_perceive() {
            let (s, c) = bearing.sin_cos();
            let (hx, hy) = (self.x + s * at0, self.y + c * at0);
            if self.misses(ctx, hx, hy) {
                self.plan.offset = 0.0;
                self.plan.missed = true;
                return None;
            }
        }
        for deg in [12.0, -12.0, 24.0, -24.0, 40.0, -40.0, 60.0, -60.0] {
            let off = deg * DEG;
            let (v, _) = self.assess(g, bearing + off, look, mat);
            if !v.blocked() {
                self.plan.offset = off;
                self.plan.missed = false;
                return None;
            }
        }
        self.plan.missed = false;
        if matches!(v0, Verdict::Steep(_)) {
            // the rover tries the climb anyway and fails by wheel slip
            self.plan.offset = 0.0;
            return None;
        }
        self.halt();
        Some(DriveOutcome::Aborted(format!("{} {:.0} m AHEAD - NO SAFE PATH, TRY ANOTHER WAY", v0.describe(), at0)))
    }

    /// Drives over an edge: slides to the bottom and takes damage, or is lost.
    fn fall(&mut self, ctx: &DriveCtx, x: f64, y: f64) -> DriveOutcome {
        let g = ctx.ground;
        let h0 = g.height(self.x, self.y) as f64;
        let (x0, y0) = (self.x, self.y);
        let (s, c) = self.heading.sin_cos();
        let (mut px, mut py) = (x, y);
        let mut travelled = 0.0;
        while travelled < 80.0 {
            let p = probe(g, px, py, self.heading);
            if -p.along.atan() / DEG < 18.0 && travelled > 1.0 {
                break;
            }
            px += s * 0.7;
            py += c * 0.7;
            travelled += 0.7;
        }
        self.x = px;
        self.y = py;
        // the step over the edge and the slide are wheel travel like any other
        self.odometer += (px - x0).hypot(py - y0);
        self.settle(g);
        let height = (h0 - g.height(px, py) as f64).max(0.0);
        self.speed = 0.0;
        self.plan = Plan::default();
        let key = (px.floor() as i64, py.floor() as i64);
        let fatal = if ctx.chaos.level() <= 0.0 { height >= 6.0 } else { (ctx.chaos.draw(key.0, key.1, 0xFA12) as f64) < ((height - 2.0) / 6.0).clamp(0.0, 1.0) };
        if fatal {
            return self.die(&format!("ROVER LOST: FELL {:.1} m", height));
        }
        let damage = (height * 16.0 + 6.0 * ctx.chaos.gauss(key.0, key.1, 0xFA13) as f64).max(2.0);
        self.health = (self.health - damage).max(1.0);
        self.power_use_w = BASE_LOAD_W;
        DriveOutcome::Aborted(format!("FELL {:.1} m - DAMAGED, HEALTH {:.0}%", height, self.health))
    }
}

pub fn wrap_pi(a: f64) -> f64 {
    let t = (a + std::f64::consts::PI).rem_euclid(TAU);
    t - std::f64::consts::PI
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ground::FnGround;

    fn run(g: &dyn Ground, chaos: &Chaos, r: &mut Rover, target: (f64, f64), speed: f64, max_s: f64) -> (DriveOutcome, f64, f64) {
        let ctx = DriveCtx { ground: g, chaos, rtg_w: 50_000.0, sensing_m: 20.0 };
        let (mut t, mut vmax) = (0.0, 0.0f64);
        loop {
            let out = r.drive_step(0.1, target, speed, &ctx);
            t += 0.1;
            vmax = vmax.max(r.speed);
            if out != DriveOutcome::Driving || t > max_s {
                return (out, t, vmax);
            }
        }
    }

    #[test]
    fn drives_across_flat_ground_to_a_waypoint_below_the_speed_limit() {
        let g = FnGround::flat(10.0, 0.0, 100.0);
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, t, vmax) = run(&g, &chaos, &mut r, (0.0, 300.0), MAX_SPEED_MS, 600.0);
        assert_eq!(out, DriveOutcome::Arrived);
        assert!(vmax <= MAX_SPEED_MS + 1e-9, "{}", vmax);
        assert!(vmax > 3.5, "should reach a good cruise speed: {}", vmax);
        assert!(r.odometer > 295.0 && r.odometer < 320.0, "{}", r.odometer);
        assert!(t > 300.0 / MAX_SPEED_MS, "cannot beat the speed limit: {} s", t);
        assert!((r.y - 300.0).abs() < ARRIVE_M + 0.5);
        assert!(r.power_use_w >= BASE_LOAD_W);
    }

    #[test]
    fn a_climb_beyond_the_limit_ends_in_a_recoverable_abort() {
        // a 36 degree ramp starting 50 m north of the rover
        let g = FnGround::new(10.0, 0.0, |_, y| if y > 50.0 { ((y - 50.0) * 0.727) as f32 } else { 0.0 });
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, t, _) = run(&g, &chaos, &mut r, (0.0, 200.0), 3.0, 900.0);
        match out {
            DriveOutcome::Aborted(msg) => assert!(msg.contains("SLOP") || msg.contains("STEEP") || msg.contains("AHEAD"), "{}", msg),
            other => panic!("expected an abort, got {:?} after {} s", other, t),
        }
        assert!(r.dead.is_none() && r.health == 100.0, "the rover must survive");
        assert!(r.y < 120.0, "stopped on the way up: {}", r.y);
        // recoverable: it can drive away to the east afterwards
        let back = (150.0, r.y.min(40.0));
        let (out, _, _) = run(&g, &chaos, &mut r, back, 3.0, 600.0);
        assert!(matches!(out, DriveOutcome::Arrived | DriveOutcome::Aborted(_)), "{:?}", out);
        assert!(r.dead.is_none());
    }

    #[test]
    fn cliffs_are_avoided_at_randomness_zero_for_every_approach() {
        // a 30 m deep trench across the way, 100 m north
        let g = FnGround::new(10.0, 0.0, |_, y| if y > 100.0 && y < 140.0 { -30.0 } else { 0.0 });
        let chaos = Chaos::deterministic();
        for speed in [2.0, 5.0, MAX_SPEED_MS] {
            let mut r = Rover::new(&g, 3.0, 0.0, 0.0);
            let (out, _, _) = run(&g, &chaos, &mut r, (0.0, 300.0), speed, 400.0);
            assert!(r.dead.is_none() && r.health == 100.0, "speed {}: {:?}", speed, out);
            assert!(r.y < 100.0, "speed {} ended at y={}", speed, r.y);
            assert!(matches!(out, DriveOutcome::Aborted(_) | DriveOutcome::Driving), "{:?}", out);
        }
    }

    #[test]
    fn a_rover_facing_a_cliff_turns_on_the_spot_before_driving_away() {
        // a 30 m deep drop 2.5 m ahead of the rover, which faces it and has to go the other way
        let g = FnGround::new(10.0, 0.0, |_, y| if y > 2.5 { -30.0 } else { 0.0 });
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: 50_000.0, sensing_m: 20.0 };
        let (mut ymax, mut out) = (r.y, DriveOutcome::Driving);
        for _ in 0..3000 {
            out = r.drive_step(0.1, (0.0, -100.0), 4.0, &ctx);
            ymax = ymax.max(r.y);
            if out != DriveOutcome::Driving {
                break;
            }
        }
        assert_eq!(out, DriveOutcome::Arrived, "{:?}", out);
        assert!(r.dead.is_none() && r.health == 100.0);
        assert!(ymax < 0.2, "no rolling towards the edge while turning: {} m", ymax);
    }

    #[test]
    fn a_short_drive_is_not_refused_for_a_cliff_beyond_its_waypoint() {
        // a small plateau: the waypoint is 5 m away and the ground drops off all round at 5.5 m
        let g = FnGround::new(10.0, 0.0, |x, y| if x.hypot(y) > 5.5 { -30.0 } else { 0.0 });
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, _, _) = run(&g, &chaos, &mut r, (0.0, 5.0), 3.0, 60.0);
        assert_eq!(out, DriveOutcome::Arrived, "{:?}", out);
        assert!(r.dead.is_none() && r.health == 100.0);
    }

    #[test]
    fn perception_misses_cause_falls_only_when_randomness_is_on() {
        // a 4 m deep step down across the way: a fall that is sometimes survived and sometimes not
        let g = FnGround::new(10.0, 0.0, |_, y| if y > 100.0 { -4.0 } else { 0.0 });
        let (mut falls, mut dead) = (0, 0);
        let trials = 400u64;
        for seed in 0..trials {
            let chaos = Chaos::new(2.0, seed);
            let mut r = Rover::new(&g, 3.0 + (seed % 50) as f64 * 8.0, 0.0, 0.0);
            let goal = (r.x, 200.0);
            let x0 = r.x;
            let (out, _, _) = run(&g, &chaos, &mut r, goal, 4.0, 200.0);
            match out {
                DriveOutcome::Died(_) => dead += 1,
                DriveOutcome::Aborted(m) if m.contains("FELL") => {
                    assert!(r.health < 100.0, "a fall hurts");
                    assert!(r.odometer + 1e-6 >= (r.x - x0).hypot(r.y), "the slide is counted: odometer {} for {} m made good", r.odometer, (r.x - x0).hypot(r.y));
                    falls += 1;
                }
                _ => {}
            }
        }
        let total = falls + dead;
        assert!(total > 5 && total < trials as i32 / 3, "some but not many falls at level 2: {} of {}", total, trials);
        assert!(dead > 0 && falls > 0, "a 4 m drop is sometimes survived: {} dead, {} damaged", dead, falls);
        // the same places at level 1 fail less often
        let mut level1 = 0;
        for seed in 0..trials {
            let chaos = Chaos::new(1.0, seed);
            let mut r = Rover::new(&g, 3.0 + (seed % 50) as f64 * 8.0, 0.0, 0.0);
            let goal = (r.x, 200.0);
            let (out, _, _) = run(&g, &chaos, &mut r, goal, 4.0, 200.0);
            if matches!(out, DriveOutcome::Died(_)) || matches!(&out, DriveOutcome::Aborted(m) if m.contains("FELL")) {
                level1 += 1;
            }
        }
        assert!(level1 < total, "level 1 ({}) is gentler than level 2 ({})", level1, total);
    }

    #[test]
    fn power_and_sand_limit_the_speed() {
        let g = FnGround::flat(10.0, 0.0, 0.0);
        let chaos = Chaos::deterministic();
        let sand = FnGround::flat(10.0, 0.0, 0.0).with_sand(|_, _| true);
        let mut r = Rover::new(&sand, 0.0, 0.0, 0.0);
        let (_, _, vmax_sand) = run(&sand, &chaos, &mut r, (0.0, 200.0), MAX_SPEED_MS, 300.0);
        assert!(vmax_sand <= 3.61, "loose sand is slow: {}", vmax_sand);
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: BASE_LOAD_W + 3000.0, sensing_m: 20.0 };
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        let mut vmax = 0.0f64;
        for _ in 0..1200 {
            r.drive_step(0.1, (0.0, 500.0), MAX_SPEED_MS, &ctx);
            vmax = vmax.max(r.speed);
        }
        assert!(vmax > 0.8 && vmax < 1.3, "3 kW of spare power only moves 3.2 t at about 1.2 m/s: {}", vmax);
    }

    #[test]
    fn stopping_distance_bounds_the_speed() {
        assert!(Rover::safe_speed(20.0, MAT_ROCK, 0.0) > Rover::safe_speed(20.0, MAT_SAND, 0.0));
        assert!(Rover::safe_speed(8.0, MAT_REGOLITH, 0.0) < Rover::safe_speed(20.0, MAT_REGOLITH, 0.0));
        assert!(Rover::safe_speed(20.0, MAT_REGOLITH, 25.0) < Rover::safe_speed(20.0, MAT_REGOLITH, 0.0));
        assert!(Rover::safe_speed(1000.0, MAT_ROCK, 0.0) <= MAX_SPEED_MS);
    }
}

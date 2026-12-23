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

/// The steepest slope the rover climbs on loose sand, degrees: what a game has unless it is set up otherwise.
pub const SLOPE_DEFAULT_DEG: f64 = 14.0;
pub const SLOPE_MIN_DEG: f64 = 4.0;
pub const SLOPE_MAX_DEG: f64 = 60.0;
/// What the low range (the reductor) adds to every climb limit, degrees.
pub const LOW_RANGE_BONUS_DEG: f64 = 10.0;
/// The speed limit of the low range: five times less than the highest speed of the rover.
pub const LOW_RANGE_SPEED_MS: f64 = MAX_SPEED_MS / 5.0;
/// In the low range the rover is given one waypoint at a time, at most this far from it, metres.
pub const LOW_RANGE_MAX_LEG_M: f64 = 1000.0;
/// What a slope takes from the speed never stops the rover: close to its limit it creeps on at this speed (m/s).
const CREEP_MS: f64 = 0.12;
/// The rover brakes for a waypoint at this rate (m/s^2), and over the last half metre ever more gently (the speed a fixed
/// share, `ARRIVE_GAIN` per second, of the way left: at the join it brakes with the 2 m/s^2 its brakes have), down to
/// `ARRIVE_CRAWL_MS` where it stops, `ARRIVE_M` short of the waypoint: it does not come to a dead stop from two metres a second.
const ARRIVE_BRAKE: f64 = 1.0;
const ARRIVE_GAIN: f64 = 2.0;
const ARRIVE_CRAWL_MS: f64 = 0.1;
/// No ground is climbed beyond this, whatever the ability and the gear.
const CLIMB_CAP_DEG: f64 = 80.0;
/// What ground that a slab of CO2 ice covers all over takes from the climb limit of every kind of ground, degrees.
pub const ICE_CLIMB_LOSS_DEG: f64 = 4.0;
/// Weak spots in the crust of a thawing slab: the chance that a cell of `CRUST_CELL_M` metres has one, per metre of its
/// length, where the slab covers the ground all over and thaws at full speed.
const CRUST_BREAK_PER_M: f64 = 0.0004;
const CRUST_CELL_M: f64 = 3.0;

/// How steep the ground may be for the rover. The climb ability the game was set up with (`max_slope`, the limit on loose
/// sand) sets the climb limits of every kind of ground, the low range adds to them, and the limits that are not about
/// climbing, which are about sliding and tipping over, move half as far as the ability does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub max_slope: f64,
    pub low_range: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits::new(SLOPE_DEFAULT_DEG, false)
    }
}

impl Limits {
    pub fn new(max_slope: f64, low_range: bool) -> Limits {
        let max_slope = if max_slope.is_finite() { max_slope.clamp(SLOPE_MIN_DEG, SLOPE_MAX_DEG) } else { SLOPE_DEFAULT_DEG };
        Limits { max_slope, low_range }
    }

    /// The steepest climb on a kind of ground, degrees.
    pub fn climb(&self, mat: u8) -> f64 {
        let ground = match mat {
            MAT_SAND => 0.0,
            MAT_ICE => -2.0,
            MAT_ROCK => 14.0,
            _ => 10.0,
        };
        ((self.max_slope + ground).max(2.0) + if self.low_range { LOW_RANGE_BONUS_DEG } else { 0.0 }).min(CLIMB_CAP_DEG)
    }

    fn shift(&self) -> f64 {
        0.5 * (self.max_slope - SLOPE_DEFAULT_DEG)
    }

    /// The steepest slope across the way that is driven along.
    pub fn side(&self) -> f64 {
        (SIDE_LIMIT_DEG + self.shift()).max(12.0)
    }

    /// The steepest way down that is driven.
    pub fn descent(&self) -> f64 {
        (DESCENT_LIMIT_DEG + self.shift()).max(20.0)
    }

    /// The slope across at which the rover tips over, and down which it falls.
    pub fn tip(&self) -> f64 {
        (ROLLOVER_DEG + self.shift()).max(self.side() + 10.0)
    }

    /// How far the ground may fall between two looks 1.5 m apart before it is a drop-off: a metre, or more where the
    /// descent limit allows ways down that are steeper than that.
    pub fn drop_m(&self) -> f64 {
        (1.5 * self.descent().to_radians().tan()).max(1.0)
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
pub(crate) enum Verdict {
    Clear,
    /// Passable at a reduced speed (factor 0..1).
    Slow(f64),
    Steep(f64),
    Obstacle,
    Tilt,
    Cliff,
}

impl Verdict {
    pub(crate) fn rank(self) -> u8 {
        match self {
            Verdict::Clear => 0,
            Verdict::Slow(_) => 1,
            Verdict::Steep(_) => 2,
            Verdict::Obstacle => 3,
            Verdict::Tilt => 4,
            Verdict::Cliff => 5,
        }
    }
    pub(crate) fn blocked(self) -> bool {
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

/// What the rover makes of one place of its way: `drop` is how far the ground fell since the place before it.
pub(crate) fn verdict(lim: &Limits, mat: u8, p: &Probe, drop: f64) -> Verdict {
    let limit = lim.climb(mat);
    let up = p.along.atan() / DEG;
    let side = p.across.atan().abs() / DEG;
    let bump = p.bump(mat);
    if drop > lim.drop_m() || -up > lim.descent() {
        Verdict::Cliff
    } else if side > lim.side() {
        Verdict::Tilt
    } else if bump > WHEEL_STEP_M {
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
        f *= (1.0 - bump / 0.6).clamp(0.3, 1.0);
        if f < 0.97 {
            Verdict::Slow(f)
        } else {
            Verdict::Clear
        }
    }
}

/// Whether the reason a drive was given up is a slope that was too steep to climb or to drive along.
pub fn is_slope_fault(reason: &str) -> bool {
    reason.contains("SLOPE")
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

/// What the steepness of the ground itself makes of the height change between wheels 0.7 m apart, beyond what the slopes of
/// the default rover's climb limit make of it: ground steeper than that is the climb limit's business, and a rover that
/// climbs more must not take it for an obstacle (the default rover is not affected, below its limit).
fn slope_step(mat: u8, along: f64) -> f64 {
    0.7 * (along.abs() - Limits::default().climb(mat).to_radians().tan()).max(0.0)
}

impl Probe {
    /// The largest height change between neighbouring wheels, less what the slope explains: a ledge or a rock.
    pub fn bump(&self, mat: u8) -> f64 {
        (self.step - slope_step(mat, self.along)).max(0.0)
    }

    /// The largest rise between neighbouring wheels, less what a slope up explains.
    pub fn bump_up(&self, mat: u8) -> f64 {
        (self.rise - slope_step(mat, self.along.max(0.0))).max(0.0)
    }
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
    /// The steepest slope the rover climbs on loose sand, degrees (`Limits` has the rest of its abilities).
    pub max_slope: f64,
    /// How much of the ground under the wheels a slab of CO2 ice covers, 0..1 (set from the weather at the rover at every
    /// sensor sample, and held in between; saved with the game).
    pub frost: f64,
    /// How fast that slab thaws, 0..1: the sunlight that turns to gas, against 120 W/m2 (held and saved like `frost`).
    pub thaw: f64,
    /// The cell of the ground where the crust was last looked at (saved with the game, see `save::Held`).
    pub(crate) crust_cell: Option<(i64, i64)>,
    /// The pull of gravity where the rover is, m/s^2: what its gravimeter read at the last sensor sample (held in between,
    /// like `frost`; a loaded game takes it from its last sample). The drive works with it: what a climb takes, how far
    /// the rover needs to stop on the way down.
    pub g: f64,
}

#[derive(Clone, Copy)]
pub struct DriveCtx<'a> {
    pub ground: &'a dyn Ground,
    pub chaos: &'a Chaos,
    /// RTG electric output now, watts.
    pub rtg_w: f64,
    /// Distance at which the stereo cameras and lidar still see hazards, metres.
    pub sensing_m: f64,
    /// The low range (the reductor) is engaged.
    pub low_range: bool,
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
            max_slope: SLOPE_DEFAULT_DEG,
            frost: 0.0,
            thaw: 0.0,
            crust_cell: None,
            g: MARS_G,
        };
        r.settle(g);
        r
    }

    /// Takes the gravimeter's reading of a sensor sample (one that is not a number leaves the pull as it was).
    pub fn hold_gravity(&mut self, g: f32) {
        if g.is_finite() && g > 0.0 {
            self.g = g as f64;
        }
    }

    /// What the ground may be like for the rover now.
    pub fn limits(&self, ctx: &DriveCtx) -> Limits {
        Limits::new(self.max_slope - ICE_CLIMB_LOSS_DEG * self.frost.clamp(0.0, 1.0), ctx.low_range)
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
    fn assess(&self, g: &dyn Ground, heading: f64, look: f64, mat: u8, lim: &Limits) -> (Verdict, f64) {
        let (s, c) = heading.sin_cos();
        let mut worst = Verdict::Clear;
        let mut at = 0.0;
        let mut d = 1.5;
        let mut prev_h = probe(g, self.x, self.y, heading).h;
        while d <= look {
            let (px, py) = (self.x + s * d, self.y + c * d);
            let p = probe(g, px, py, heading);
            let drop = prev_h - p.h;
            prev_h = p.h;
            let v = verdict(lim, mat, &p, drop);
            if v.rank() > worst.rank() || (v.rank() == worst.rank() && matches!(v, Verdict::Slow(f) if matches!(worst, Verdict::Slow(w) if f < w))) {
                worst = v;
                at = d;
            }
            d += 1.5;
        }
        (worst, at)
    }

    /// Highest speed from which the rover can still stop inside its sensing range, where gravity pulls with `g` (m/s^2):
    /// on the way down it pulls the rover on while the brakes hold it back.
    pub fn safe_speed(sensing_m: f64, mat: u8, slope_down_deg: f64, g: f64) -> f64 {
        let a = 1.5 * traction(mat) - g * slope_down_deg.max(0.0).to_radians().sin() * 0.5;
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

    pub fn die(&mut self, why: &str) -> DriveOutcome {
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
        let lim = self.limits(ctx);
        let limit = lim.climb(mat);
        let up = here.along.atan() / DEG;
        let health_k = 0.4 + 0.6 * (self.health / 100.0).clamp(0.0, 1.0);
        let mut v_t = cmd_speed.min(if ctx.low_range { LOW_RANGE_SPEED_MS } else { MAX_SPEED_MS }) * health_k;
        v_t = v_t.min(Self::safe_speed(ctx.sensing_m, mat, (-up).max(0.0), self.g));
        if mat == MAT_SAND {
            v_t = v_t.min(3.6);
        }
        let flat_speed = v_t;
        let slow = if up > 0.0 { (1.0 - (up / limit).powi(2)).clamp(0.0, 1.0) } else if -up > 10.0 { (1.0 - (-up - 10.0) / 22.0).clamp(0.3, 1.0) } else { 1.0 };
        v_t *= slow * (1.0 - here.bump(mat) / 0.6).clamp(0.3, 1.0);
        // what a slope takes from the speed never stops the rover: close to its limit it creeps on
        v_t = v_t.max(CREEP_MS.min(flat_speed));
        // power: what the RTGs leave after the base load
        let avail = (ctx.rtg_w - BASE_LOAD_W).max(500.0);
        let force = MASS_KG * self.g * (rolling_resistance(mat) * up.to_radians().cos() + up.to_radians().sin());
        if force > 1.0 {
            v_t = v_t.min(avail * 0.55 / force);
        }
        if err.abs() > PIVOT_DEG * DEG {
            v_t = 0.0;
        } else if err.abs() > 20.0 * DEG {
            v_t = v_t.min(0.8);
        }
        let left = (dist - ARRIVE_M).max(0.0);
        v_t = v_t.min((2.0 * ARRIVE_BRAKE * left).sqrt().min(ARRIVE_GAIN * left).max(ARRIVE_CRAWL_MS));
        let climbing_too_steep = up > limit;
        if climbing_too_steep {
            v_t = 0.25;
        }
        let accel = if v_t > self.speed { 0.6 } else { 2.0 };
        self.speed += (v_t - self.speed).clamp(-accel * dt, accel * dt);

        // wheels slip when the climb is beyond the limit: no progress, and after a while the rover gives up
        if climbing_too_steep {
            self.struggle += dt * (1.0 + (up - limit) / 4.0);
            self.power_use_w = BASE_LOAD_W + drive_power_w(MASS_KG, self.g, 0.5, up, rolling_resistance(mat)).min(avail);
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
        if step > 0.01 && (drop > 1.0 || (down > lim.tip() && drop > 0.25 * step)) {
            return self.fall(ctx, nx, ny);
        }
        if tip > lim.tip() {
            self.x = nx;
            self.y = ny;
            self.settle(g);
            return self.die("ROVER TIPPED OVER ON A STEEP SIDE SLOPE");
        }
        let blocking = there.bump_up(mat);
        if blocking > STUCK_STEP_M && step > 0.01 {
            self.halt();
            self.settle(g);
            return DriveOutcome::Aborted(format!("BLOCKED BY A {:.1} m OBSTACLE - TRY ANOTHER WAY", blocking));
        }
        self.x = nx;
        self.y = ny;
        self.odometer += step;
        self.settle(g);
        // the crust of a thawing slab of CO2 ice breaks under the wheels in weak spots, a fixed pattern on the ground
        if self.frost > 0.3 && self.thaw > 0.05 && step > 0.01 {
            let cell = ((nx / CRUST_CELL_M).floor() as i64, (ny / CRUST_CELL_M).floor() as i64);
            if self.crust_cell != Some(cell) {
                self.crust_cell = Some(cell);
                let weak = hash2f(cell.0, cell.1, ctx.chaos.feature_seed(cell.0 ^ cell.1, 0xC2A5)) as f64;
                if weak < CRUST_BREAK_PER_M * CRUST_CELL_M * self.frost * self.thaw * ctx.chaos.boost() as f64 * (1.0 + 3.0 * ctx.chaos.extreme() as f64) {
                    self.halt();
                    self.health = (self.health - 3.0).max(1.0);
                    return DriveOutcome::Aborted("ICE CRUST GAVE WAY: THE WHEELS BROKE THROUGH A THAWING CO2 SLAB - RECOVER (R) OR TRY ANOTHER WAY".to_string());
                }
            }
        }
        let p_drive = drive_power_w(MASS_KG, self.g, self.speed, up, rolling_resistance(mat));
        self.power_use_w = BASE_LOAD_W + p_drive.min(avail);
        DriveOutcome::Driving
    }

    /// Looks ahead and picks a heading offset; returns an outcome when the command has to end.
    fn decide(&mut self, ctx: &DriveCtx, bearing: f64, dist: f64) -> Option<DriveOutcome> {
        let g = ctx.ground;
        let mat = g.material(self.x, self.y);
        let lim = self.limits(ctx);
        // ground beyond the waypoint is never driven over: the rover stops ARRIVE_M short of it
        let look = (self.speed * 2.2 + 7.0).clamp(8.0, ctx.sensing_m.max(8.0)).min((dist - ARRIVE_M).max(3.0));
        let (v0, at0) = self.assess(g, bearing, look, mat, &lim);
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
            let (v, _) = self.assess(g, bearing + off, look, mat, &lim);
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
        run_in(g, chaos, r, target, speed, max_s, false)
    }

    fn run_in(g: &dyn Ground, chaos: &Chaos, r: &mut Rover, target: (f64, f64), speed: f64, max_s: f64, low_range: bool) -> (DriveOutcome, f64, f64) {
        let ctx = DriveCtx { ground: g, chaos, rtg_w: 50_000.0, sensing_m: 20.0, low_range };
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
    fn the_rover_brakes_for_a_waypoint_no_harder_than_its_brakes_can_and_stops_from_a_crawl() {
        let g = FnGround::flat(10.0, 0.0, 100.0);
        let chaos = Chaos::deterministic();
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: 50_000.0, sensing_m: 20.0, low_range: false };
        for (target, speed) in [((0.0f64, 300.0f64), MAX_SPEED_MS), ((0.0, 12.0), MAX_SPEED_MS), ((30.0, 40.0), 2.0), ((0.0, 3.0), MAX_SPEED_MS)] {
            let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
            r.heading = target.0.atan2(target.1);
            let (mut v0, mut t, mut top) = (r.speed, 0.0, 0.0f64);
            loop {
                let out = r.drive_step(0.1, target, speed, &ctx);
                let dv = r.speed - v0;
                assert!(dv >= -2.0 * 0.1 - 1e-9, "to {:?}: {} -> {} m/s in 0.1 s ({:?})", target, v0, r.speed, out);
                (v0, t, top) = (r.speed, t + 0.1, top.max(r.speed));
                if out != DriveOutcome::Driving {
                    assert_eq!(out, DriveOutcome::Arrived);
                    break;
                }
                assert!(t < 600.0);
            }
            let d = (r.x - target.0).hypot(r.y - target.1);
            assert!((ARRIVE_M - 0.2..ARRIVE_M + 1e-9).contains(&d), "it stops where it stopped before, {} m short", d);
            if target.1 > 100.0 {
                assert!(top > 3.5 && t < 300.0 / 3.5 + 15.0, "it still drives at its pace: {} m/s, {} s", top, t);
            }
        }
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
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: 50_000.0, sensing_m: 20.0, low_range: false };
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
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: BASE_LOAD_W + 3000.0, sensing_m: 20.0, low_range: false };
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
        let g = MARS_G;
        assert!(Rover::safe_speed(20.0, MAT_ROCK, 0.0, g) > Rover::safe_speed(20.0, MAT_SAND, 0.0, g));
        assert!(Rover::safe_speed(8.0, MAT_REGOLITH, 0.0, g) < Rover::safe_speed(20.0, MAT_REGOLITH, 0.0, g));
        assert!(Rover::safe_speed(20.0, MAT_REGOLITH, 25.0, g) < Rover::safe_speed(20.0, MAT_REGOLITH, 0.0, g));
        assert!(Rover::safe_speed(1000.0, MAT_ROCK, 0.0, g) <= MAX_SPEED_MS);
    }

    #[test]
    fn the_pull_of_gravity_where_the_rover_is_sets_what_a_climb_takes_and_how_fast_it_may_go_down() {
        let g = FnGround::flat(10.0, 0.0, 0.0);
        let chaos = Chaos::deterministic();
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: BASE_LOAD_W + 3000.0, sensing_m: 20.0, low_range: false };
        // with power to spare for 3 kW only, the speed is what the power can push against gravity: by the poles (3.758 m/s^2)
        // slower than on top of Olympus Mons (3.661)
        let top = |pull: f32| {
            let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
            r.hold_gravity(pull);
            let mut vmax = 0.0f64;
            for _ in 0..1200 {
                r.drive_step(0.1, (0.0, 500.0), MAX_SPEED_MS, &ctx);
                vmax = vmax.max(r.speed);
            }
            vmax
        };
        let (pole, summit) = (top(3.758), top(3.661));
        assert!((summit / pole - 3.758 / 3.661).abs() < 2e-3, "the speed goes with 1/g: {} {}", pole, summit);
        // on the way down gravity pulls the rover on while it brakes: where it pulls harder the rover goes down slower
        assert!(Rover::safe_speed(20.0, MAT_REGOLITH, 12.0, 3.758) < Rover::safe_speed(20.0, MAT_REGOLITH, 12.0, 3.661));
        assert_eq!(Rover::safe_speed(20.0, MAT_REGOLITH, 0.0, 3.758), Rover::safe_speed(20.0, MAT_REGOLITH, 0.0, 3.661), "not on the flat");
        // a reading that is not a number (or none) leaves the pull as it was
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        assert_eq!(r.g, MARS_G);
        r.hold_gravity(3.7);
        r.hold_gravity(f32::NAN);
        r.hold_gravity(0.0);
        assert_eq!(r.g, 3.7f32 as f64);
    }

    fn climbs(lim: &Limits) -> [f64; 4] {
        [lim.climb(MAT_SAND), lim.climb(MAT_ICE), lim.climb(MAT_REGOLITH), lim.climb(MAT_ROCK)]
    }

    #[test]
    fn the_default_limits_are_the_ones_the_rover_always_had() {
        let d = Limits::default();
        assert_eq!(climbs(&d), [14.0, 12.0, 24.0, 28.0]);
        assert_eq!((d.side(), d.descent(), d.tip(), d.drop_m()), (22.0, 30.0, 38.0, 1.0));
        assert_eq!(d, Limits::new(SLOPE_DEFAULT_DEG, false));
        assert_eq!(Rover::new(&FnGround::flat(0.0, 0.0, 0.0), 0.0, 0.0, 0.0).max_slope, SLOPE_DEFAULT_DEG);
    }

    #[test]
    fn the_climb_ability_moves_every_limit_and_is_kept_between_4_and_60_degrees() {
        let hard = Limits::new(4.0, false);
        assert_eq!(climbs(&hard), [4.0, 2.0, 14.0, 18.0]);
        assert_eq!((hard.side(), hard.descent(), hard.tip()), (17.0, 25.0, 33.0));
        let strong = Limits::new(60.0, false);
        assert_eq!(climbs(&strong), [60.0, 58.0, 70.0, 74.0]);
        assert_eq!((strong.side(), strong.descent(), strong.tip()), (45.0, 53.0, 61.0));
        assert!(strong.drop_m() > 1.9 && strong.drop_m() < 2.1, "{}", strong.drop_m());
        let mut last = Limits::new(SLOPE_MIN_DEG, false);
        for s in 5..=60 {
            let l = Limits::new(s as f64, false);
            assert!(l.climb(MAT_SAND) > last.climb(MAT_SAND) && l.side() >= last.side() && l.descent() >= last.descent() && l.tip() >= last.tip());
            assert!(l.tip() >= l.side() + 10.0, "the rover tips over only well beyond the slope it slides on: {}", s);
            last = l;
        }
        // out of range and nonsense are put right
        assert_eq!(Limits::new(1.0, false).max_slope, SLOPE_MIN_DEG);
        assert_eq!(Limits::new(90.0, false).max_slope, SLOPE_MAX_DEG);
        assert_eq!(Limits::new(f64::NAN, false).max_slope, SLOPE_DEFAULT_DEG);
        assert_eq!(Limits::new(f64::INFINITY, false).max_slope, SLOPE_DEFAULT_DEG);
    }

    #[test]
    fn the_low_range_adds_ten_degrees_to_every_climb_but_never_beyond_80() {
        assert_eq!(climbs(&Limits::new(14.0, true)), [24.0, 22.0, 34.0, 38.0]);
        assert_eq!(climbs(&Limits::new(4.0, true)), [14.0, 12.0, 24.0, 28.0]);
        assert_eq!(climbs(&Limits::new(60.0, true)), [70.0, 68.0, 80.0, 80.0], "capped at 80");
        let (n, l) = (Limits::new(25.0, false), Limits::new(25.0, true));
        assert_eq!((n.side(), n.descent(), n.tip()), (l.side(), l.descent(), l.tip()), "only the climb changes in the low range");
        let g = FnGround::flat(0.0, 0.0, 0.0);
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        r.max_slope = 33.0;
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: 50_000.0, sensing_m: 20.0, low_range: true };
        assert_eq!(r.limits(&ctx), Limits::new(33.0, true));
        assert_eq!(r.limits(&DriveCtx { low_range: false, ..ctx }), Limits::new(33.0, false));
    }

    fn probe_of(up_deg: f64, across_deg: f64, step: f64) -> Probe {
        let (along, across) = (up_deg.to_radians().tan(), across_deg.to_radians().tan());
        Probe { h: 0.0, along, across, step, rise: if up_deg > 0.0 { step } else { 0.0 } }
    }

    #[test]
    fn the_verdict_of_a_place_follows_the_limits_of_the_rover() {
        let d = Limits::default();
        assert_eq!(verdict(&d, MAT_SAND, &probe_of(0.0, 0.0, 0.0), 0.0), Verdict::Clear);
        assert!(matches!(verdict(&d, MAT_SAND, &probe_of(10.0, 0.0, 0.0), 0.0), Verdict::Slow(f) if (f - (1.0 - (10.0f64 / 14.0).powi(2))).abs() < 1e-9));
        assert!(matches!(verdict(&d, MAT_SAND, &probe_of(15.0, 0.0, 0.0), 0.0), Verdict::Steep(u) if (u - 15.0).abs() < 1e-9), "beyond the limit of sand");
        assert!(matches!(verdict(&d, MAT_ROCK, &probe_of(15.0, 0.0, 0.0), 0.0), Verdict::Slow(_)), "the same slope on rock is fine");
        assert_eq!(verdict(&d, MAT_SAND, &probe_of(-31.0, 0.0, 0.0), 0.0), Verdict::Cliff, "too steep down");
        assert!(!verdict(&d, MAT_SAND, &probe_of(-29.0, 0.0, 0.0), 0.0).blocked());
        assert_eq!(verdict(&d, MAT_SAND, &probe_of(0.0, 23.0, 0.0), 0.0), Verdict::Tilt);
        assert_eq!(verdict(&d, MAT_SAND, &probe_of(0.0, 0.0, 0.5), 0.0), Verdict::Obstacle, "a ledge of 0.5 m");
        assert_eq!(verdict(&d, MAT_SAND, &probe_of(0.0, 0.0, 0.0), 1.2), Verdict::Cliff, "ground that falls 1.2 m in 1.5 m");
        // a rover of 4 degrees refuses what the default rover takes, one of 30 takes what it refuses
        let hard = Limits::new(4.0, false);
        assert!(matches!(verdict(&hard, MAT_SAND, &probe_of(5.0, 0.0, 0.0), 0.0), Verdict::Steep(_)));
        assert_eq!(verdict(&hard, MAT_SAND, &probe_of(-27.0, 0.0, 0.0), 0.0), Verdict::Cliff);
        assert!(!verdict(&d, MAT_SAND, &probe_of(-27.0, 0.0, 0.0), 0.0).blocked());
        assert_eq!(verdict(&hard, MAT_SAND, &probe_of(0.0, 18.0, 0.0), 0.0), Verdict::Tilt);
        assert!(!verdict(&d, MAT_SAND, &probe_of(0.0, 18.0, 0.0), 0.0).blocked());
        let strong = Limits::new(30.0, false);
        assert!(!verdict(&strong, MAT_SAND, &probe_of(25.0, 0.0, 0.0), 0.0).blocked());
        assert!(!verdict(&strong, MAT_SAND, &probe_of(0.0, 28.0, 0.0), 0.0).blocked());
        // the low range climbs ten degrees more
        assert!(matches!(verdict(&d, MAT_SAND, &probe_of(20.0, 0.0, 0.0), 0.0), Verdict::Steep(_)));
        assert!(!verdict(&Limits::new(14.0, true), MAT_SAND, &probe_of(20.0, 0.0, 0.0), 0.0).blocked());
    }

    #[test]
    fn a_steep_slope_is_not_an_obstacle_for_a_rover_that_climbs_it_and_a_ledge_on_it_still_is() {
        let strong = Limits::new(60.0, false);
        let slope = 55.0f64.to_radians().tan();
        // neighbouring wheels 0.7 m apart on a smooth 55 degree slope differ by 0.7 m x tan
        let smooth = Probe { h: 0.0, along: slope, across: 0.0, step: 0.7 * slope, rise: 0.7 * slope };
        assert!(0.7 * slope > WHEEL_STEP_M && 0.7 * slope < STUCK_STEP_M + 0.3);
        assert!(matches!(verdict(&strong, MAT_REGOLITH, &smooth, 0.0), Verdict::Slow(_)), "{:?}", verdict(&strong, MAT_REGOLITH, &smooth, 0.0));
        assert!(smooth.bump_up(MAT_REGOLITH) < STUCK_STEP_M);
        let ledge = Probe { step: smooth.step + 0.5, rise: smooth.rise + 0.5, ..smooth };
        assert_eq!(verdict(&strong, MAT_REGOLITH, &ledge, 0.0), Verdict::Obstacle, "half a metre more than the slope makes");
        assert!(ledge.bump_up(MAT_REGOLITH) > WHEEL_STEP_M);
        // the default rover feels nothing of it below its limit: the old numbers
        let gentle = Probe { h: 0.0, along: 20.0f64.to_radians().tan(), across: 0.0, step: 0.7 * 20.0f64.to_radians().tan(), rise: 0.7 * 20.0f64.to_radians().tan() };
        assert_eq!((gentle.bump(MAT_REGOLITH), gentle.bump_up(MAT_REGOLITH)), (gentle.step, gentle.rise));
        // and where it does, ground it refuses is refused for the slope
        assert!(matches!(verdict(&Limits::default(), MAT_REGOLITH, &smooth, 0.0), Verdict::Steep(_)), "not an obstacle but a slope");
    }

    #[test]
    fn what_ends_a_drive_on_a_slope_is_told_by_its_words() {
        assert!(is_slope_fault("WHEELS SLIPPING ON 20° SLOPE (loose sand LIMIT 14°) - TRY ANOTHER WAY"));
        assert!(is_slope_fault("SIDE SLOPE TOO STEEP 12 m AHEAD - NO SAFE PATH, TRY ANOTHER WAY"));
        assert!(!is_slope_fault("OBSTACLE TOO BIG 9 m AHEAD - NO SAFE PATH, TRY ANOTHER WAY"));
        assert!(!is_slope_fault("DROP-OFF AHEAD"));
        assert!(!is_slope_fault("BLOCKED BY A 0.9 m OBSTACLE - TRY ANOTHER WAY"));
        assert!(!is_slope_fault("FELL 3.0 m - DAMAGED, HEALTH 40%"));
        assert!(!is_slope_fault(""));
    }

    fn sand_ramp(deg: f64, from_y: f64) -> FnGround {
        let t = deg.to_radians().tan();
        FnGround::new(10.0, 0.0, move |_, y| ((y - from_y).max(0.0) * t) as f32).with_sand(|_, _| true)
    }

    #[test]
    fn close_to_its_limit_the_rover_slows_down_a_lot_but_keeps_going() {
        // 13.9 degrees of loose sand at a limit of 14: what the slope leaves of the speed is 1 %, then the creep
        let g = sand_ramp(13.9, 0.0);
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 5.0, 0.0);
        let (out, _, vmax) = run(&g, &chaos, &mut r, (0.0, 400.0), 3.0, 400.0);
        assert_eq!(out, DriveOutcome::Driving, "no abort");
        assert!(vmax < 0.2, "the speed is very low: {}", vmax);
        assert!(r.y > 5.0 + 0.1 * 300.0, "but at least the creep of 0.12 m/s goes on: it climbed {} m", r.y - 5.0);
        assert!(r.speed >= CREEP_MS - 1e-9, "{}", r.speed);
        // an easier slope is driven faster
        let g = sand_ramp(7.0, 0.0);
        let mut e = Rover::new(&g, 0.0, 5.0, 0.0);
        let (_, _, easy) = run(&g, &chaos, &mut e, (0.0, 400.0), 3.0, 60.0);
        assert!(easy > 3.0 * vmax, "{} against {}", easy, vmax);
        // the creep never exceeds what the rover was told to do
        let g = sand_ramp(13.9, 0.0);
        let mut s = Rover::new(&g, 0.0, 5.0, 0.0);
        let (_, _, slow) = run(&g, &chaos, &mut s, (0.0, 400.0), 0.05, 30.0);
        assert!(slow <= 0.05 + 1e-9, "{}", slow);
    }

    #[test]
    fn beyond_its_limit_the_wheels_slip_and_the_drive_ends_with_a_slope_fault() {
        let g = sand_ramp(30.0, 30.0);
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, _, _) = run(&g, &chaos, &mut r, (0.0, 200.0), 3.0, 900.0);
        let DriveOutcome::Aborted(msg) = out else { panic!("{:?}", out) };
        assert!(msg.contains("WHEELS SLIPPING") && msg.contains("LIMIT 14"), "{}", msg);
        assert!(is_slope_fault(&msg));
        assert!(r.dead.is_none() && r.health == 100.0 && r.y < 60.0, "it stayed at the foot of the slope: {}", r.y);
    }

    #[test]
    fn a_stronger_rover_climbs_the_slope_that_stops_the_default_one() {
        // 30 degrees of loose sand: no diagonal helps the default rover (it slides on 22 degrees across, climbs 14 along)
        let chaos = Chaos::deterministic();
        let g = sand_ramp(30.0, 20.0);
        let mut weak = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, _, _) = run(&g, &chaos, &mut weak, (0.0, 80.0), 3.0, 900.0);
        assert!(matches!(&out, DriveOutcome::Aborted(m) if is_slope_fault(m)), "{:?}", out);
        let mut strong = Rover::new(&g, 0.0, 0.0, 0.0);
        strong.max_slope = 40.0;
        let (out, _, _) = run(&g, &chaos, &mut strong, (0.0, 80.0), 3.0, 900.0);
        assert_eq!(out, DriveOutcome::Arrived, "r.y = {}", strong.y);
        // and one that climbs less than the default stops on a gentler slope
        let g = sand_ramp(12.0, 20.0);
        let mut hard = Rover::new(&g, 0.0, 0.0, 0.0);
        hard.max_slope = SLOPE_MIN_DEG;
        let (out, _, _) = run(&g, &chaos, &mut hard, (0.0, 80.0), 3.0, 900.0);
        assert!(matches!(&out, DriveOutcome::Aborted(m) if is_slope_fault(m)), "{:?}", out);
        let mut normal = Rover::new(&g, 0.0, 0.0, 0.0);
        assert_eq!(run(&g, &chaos, &mut normal, (0.0, 80.0), 3.0, 900.0).0, DriveOutcome::Arrived);
    }

    #[test]
    fn the_most_extreme_climber_drives_up_ground_as_steep_as_55_degrees() {
        // regolith: 70 degrees of climb ability, but neighbouring wheels differ by 1 m on such a slope; it eases in over 20 m
        let t = 55.0f64.to_radians().tan();
        let g = FnGround::new(10.0, 0.0, move |_, y| {
            let d = y - 20.0;
            (if d <= 0.0 { 0.0 } else if d < 20.0 { t * d * d / 40.0 } else { t * (d - 10.0) }) as f32
        });
        let chaos = Chaos::deterministic();
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        r.max_slope = SLOPE_MAX_DEG;
        let (out, _, _) = run(&g, &chaos, &mut r, (0.0, 60.0), 6.0, 900.0);
        assert_eq!(out, DriveOutcome::Arrived, "r.y = {}", r.y);
        assert!(r.dead.is_none() && r.health == 100.0);
        // the default rover is stopped by the slope, and says so
        let mut d = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, _, _) = run(&g, &chaos, &mut d, (0.0, 60.0), 6.0, 900.0);
        assert!(matches!(&out, DriveOutcome::Aborted(m) if is_slope_fault(m)), "{:?}", out);
    }

    #[test]
    fn the_low_range_climbs_ten_degrees_more_but_never_faster_than_five_km_h() {
        // 30 degrees of regolith (24 degrees for the normal gear, 34 in the low range)
        let chaos = Chaos::deterministic();
        let t = 30.0f64.to_radians().tan();
        let g = FnGround::new(10.0, 0.0, move |_, y| ((y - 20.0).max(0.0) * t) as f32);
        let mut normal = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, _, _) = run(&g, &chaos, &mut normal, (0.0, 60.0), 6.0, 900.0);
        assert!(matches!(&out, DriveOutcome::Aborted(m) if is_slope_fault(m)), "{:?}", out);
        let mut low = Rover::new(&g, 0.0, 0.0, 0.0);
        let (out, _, vmax) = run_in(&g, &chaos, &mut low, (0.0, 60.0), 6.0, 1500.0, true);
        assert_eq!(out, DriveOutcome::Arrived, "r.y = {}", low.y);
        assert!(vmax <= LOW_RANGE_SPEED_MS + 1e-9, "{} against {}", vmax, LOW_RANGE_SPEED_MS);
        // on flat ground the low range has the five times lower top speed, the normal gear has the full one
        let flat = FnGround::flat(10.0, 0.0, 0.0);
        let mut a = Rover::new(&flat, 0.0, 0.0, 0.0);
        let (_, _, slow) = run_in(&flat, &chaos, &mut a, (0.0, 600.0), MAX_SPEED_MS, 200.0, true);
        let mut b = Rover::new(&flat, 0.0, 0.0, 0.0);
        let (_, _, fast) = run_in(&flat, &chaos, &mut b, (0.0, 600.0), MAX_SPEED_MS, 200.0, false);
        assert!(slow <= MAX_SPEED_MS / 5.0 + 1e-9 && slow > 1.0, "{}", slow);
        assert!(fast > 4.0 * slow, "{} against {}", fast, slow);
        assert_eq!(LOW_RANGE_SPEED_MS * 3.6, 5.0, "5 km/h");
    }

    #[test]
    fn ice_on_the_ground_takes_up_to_four_degrees_off_the_climb_but_never_below_the_hardest_game() {
        let chaos = Chaos::deterministic();
        let g = sand_ramp(12.0, 20.0);
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: 50_000.0, sensing_m: 20.0, low_range: false };
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        assert_eq!(r.limits(&ctx), Limits::new(SLOPE_DEFAULT_DEG, false));
        r.frost = 0.5;
        assert_eq!(r.limits(&ctx), Limits::new(SLOPE_DEFAULT_DEG - 2.0, false));
        r.frost = 1.0;
        assert_eq!(r.limits(&ctx), Limits::new(SLOPE_DEFAULT_DEG - ICE_CLIMB_LOSS_DEG, false));
        r.frost = 7.0;
        assert_eq!(r.limits(&ctx), Limits::new(SLOPE_DEFAULT_DEG - ICE_CLIMB_LOSS_DEG, false), "a share of the ground is never more than all of it");
        r.max_slope = SLOPE_MIN_DEG;
        assert_eq!(r.limits(&ctx).max_slope, SLOPE_MIN_DEG);
        // 12 degrees straight ahead are no trouble for a rover of 14 on bare ground, but too much on ice
        let ahead = probe_of(12.0, 0.0, 0.0);
        let mut r = Rover::new(&g, 0.0, 0.0, 0.0);
        assert!(!verdict(&r.limits(&ctx), MAT_SAND, &ahead, 0.0).blocked());
        r.frost = 0.2;
        assert!(!verdict(&r.limits(&ctx), MAT_SAND, &ahead, 0.0).blocked(), "a little frost is not enough to stop it");
        r.frost = 1.0;
        assert!(matches!(verdict(&r.limits(&ctx), MAT_SAND, &ahead, 0.0), Verdict::Steep(_)));
        // and so it is for the drive: the same slope slows a rover of 14 degrees much less than one that ice made weaker
        let g = sand_ramp(9.0, 0.0);
        let mut bare = Rover::new(&g, 0.0, 5.0, 0.0);
        let (_, _, fast) = run(&g, &chaos, &mut bare, (0.0, 400.0), 3.0, 60.0);
        let mut iced = Rover::new(&g, 0.0, 5.0, 0.0);
        iced.frost = 1.0;
        let (_, _, slow) = run(&g, &chaos, &mut iced, (0.0, 400.0), 3.0, 60.0);
        assert!(fast > 1.4 && slow > CREEP_MS && fast > 2.0 * slow, "{} m/s on bare sand, {} m/s on ice", fast, slow);
    }

    /// Drives 20 km of flat ground north at full speed with the given ice under the wheels; where it stopped.
    fn drive_over_ice(chaos: &Chaos, frost: f64, thaw: f64, from_y: f64) -> (DriveOutcome, Rover) {
        let g = FnGround::flat(10.0, 0.0, 100.0);
        let mut r = Rover::new(&g, 0.0, from_y, 0.0);
        r.frost = frost;
        r.thaw = thaw;
        let (out, _, _) = run(&g, chaos, &mut r, (0.0, 20_000.0), MAX_SPEED_MS, 6000.0);
        (out, r)
    }

    #[test]
    fn the_crust_of_a_thawing_slab_breaks_in_weak_spots_that_stay_where_they_are() {
        let chaos = Chaos::deterministic();
        let (out, r) = drive_over_ice(&chaos, 1.0, 1.0, 0.0);
        let DriveOutcome::Aborted(msg) = out else { panic!("{:?} at y = {}", out, r.y) };
        assert!(msg.contains("ICE CRUST") && msg.contains("RECOVER"), "{}", msg);
        assert!(r.dead.is_none() && r.health == 97.0 && r.speed == 0.0, "health {} speed {}", r.health, r.speed);
        // a weak spot is part of the ground: the same drive breaks through at the same place, and the way on is open
        let (again, r2) = drive_over_ice(&chaos, 1.0, 1.0, 0.0);
        assert!(matches!(again, DriveOutcome::Aborted(_)) && (r2.y - r.y).abs() < 1e-9, "{} against {}", r2.y, r.y);
        let g = FnGround::flat(10.0, 0.0, 100.0);
        let ctx = DriveCtx { ground: &g, chaos: &chaos, rtg_w: 50_000.0, sensing_m: 20.0, low_range: false };
        let mut on = r;
        let first = on.y;
        for _ in 0..50 {
            assert_eq!(on.drive_step(0.1, (0.0, 20_000.0), MAX_SPEED_MS, &ctx), DriveOutcome::Driving, "the next try goes through the spot it broke at");
        }
        assert!(on.y > first);
    }

    #[test]
    fn the_crust_holds_where_the_ice_is_patchy_or_not_thawing_and_breaks_the_more_often_the_more_it_thaws() {
        let chaos = Chaos::deterministic();
        for (frost, thaw) in [(0.0, 1.0), (0.3, 1.0), (1.0, 0.0), (1.0, 0.05)] {
            let (out, r) = drive_over_ice(&chaos, frost, thaw, 0.0);
            assert_eq!(out, DriveOutcome::Arrived, "frost {} thaw {}: stopped at y = {}", frost, thaw, r.y);
            assert_eq!(r.health, 100.0);
        }
        // counted over many drives from different starting points: the chance grows with the thaw, and with the randomness
        let breaks = |chaos: &Chaos, thaw: f64| (0..60).filter(|k| matches!(drive_over_ice(chaos, 1.0, thaw, *k as f64 * 5_000.0).0, DriveOutcome::Aborted(_))).count();
        let (slow, fast, wild) = (breaks(&chaos, 0.1), breaks(&chaos, 1.0), breaks(&Chaos::new(2.0, 11), 0.1));
        assert!(fast >= 55 && slow < fast && wild > slow, "{} breaks in 60 drives with a slow thaw, {} with a fast one, {} with a slow one in a wild world", slow, fast, wild);
        // the extreme mode of level 2 breaks it far more often than the level 1.95 just below it: the way to a break is shorter
        let way = |chaos: &Chaos| (0..60).map(|k| (drive_over_ice(chaos, 1.0, 0.1, k as f64 * 5_000.0).1.y - k as f64 * 5_000.0).abs()).sum::<f64>();
        let (calm, wild) = (way(&Chaos::new(1.95, 11)), way(&Chaos::new(2.0, 11)));
        assert!(calm > 2.0 * wild, "{} m to the breaks at level 1.95, {} m at 2", calm, wild);
    }
}

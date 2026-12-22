//! The way out for a rover that is stuck on a slope or boxed in by ground it cannot cross: one waypoint, at most a
//! kilometre away, chosen on the ground the rover really stands on, with the speed and the gear to drive it with.

use crate::rover::{probe, verdict, wrap_pi, DriveCtx, DriveOutcome, Limits, Rover};
use crate::util::*;

/// The farthest a way out leads, metres. It is one waypoint, never farther.
pub const RECOVER_MAX_M: f64 = 1000.0;
/// A way out leads at least this far, so that the rover ends clear of the place that trapped it.
const MIN_M: f64 = 25.0;
const STEP_M: f64 = 1.5;
const HEADINGS: usize = 36;
/// How many of the best ways are driven in a dry run before the search gives up.
const TRIES: usize = 6;
const DRY_STEP_S: f64 = 0.25;
/// The shares of its climb limit that the ground at the end of a way may use: first gentle ground, then any safe ground.
const GENTLE_SHARES: [f64; 2] = [0.5, 0.8];
/// The speed a way out is driven at when it is easy and when it is as hard as the rover can take, m/s.
const EASY_MS: f64 = 3.0;
const HARD_MS: f64 = 0.3;
const LOW_RANGE_WAY_MS: f64 = 1.2;

/// The rover's decision: where to go (as longitude and latitude) and how.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecoverPlan {
    pub lon: f64,
    pub lat: f64,
    /// The speed limit of the way, m/s.
    pub speed: f64,
    /// The way needs the low range; the rover is in it for this drive only.
    pub low_range: bool,
}

/// A way out in the local frame of the ground.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Way {
    pub x: f64,
    pub y: f64,
    pub dist: f64,
    pub speed: f64,
    pub low_range: bool,
}

/// Looks round the rover, in the gear it is in first and in the low range when that leaves no way. A way is a straight
/// line of ground that the rover can cross and that ends on safe ground, and it must be one the rover really drives.
pub fn way_out(rover: &Rover, ctx: &DriveCtx) -> Result<Way, String> {
    let gears: &[bool] = if ctx.low_range { &[true] } else { &[false, true] };
    for share in GENTLE_SHARES {
        for &low_range in gears {
            let ctx = DriveCtx { low_range, ..*ctx };
            if let Some(w) = search(rover, &ctx, share) {
                return Ok(w);
            }
        }
    }
    Err("NO WAY OUT: BOXED IN BY GROUND TOO STEEP TO CROSS, EVEN IN THE LOW RANGE".to_string())
}

fn search(rover: &Rover, ctx: &DriveCtx, share: f64) -> Option<Way> {
    let lim = rover.limits(ctx);
    let mut ways: Vec<(f64, Way)> = (0..HEADINGS).filter_map(|k| march(rover, ctx, &lim, k as f64 * TAU / HEADINGS as f64, share)).collect();
    ways.sort_by(|a, b| a.0.total_cmp(&b.0));
    ways.into_iter().take(TRIES).map(|(_, w)| w).find(|w| drives(rover, ctx, w))
}

/// The nearest safe ground along a heading, with what the way costs: its length, made longer by the climbing it takes. Safe
/// ground is gentle (a share of the climb limit) and has no ledge in front of the wheels: a step beyond what the slope
/// itself makes between wheels 0.7 m apart.
fn march(rover: &Rover, ctx: &DriveCtx, lim: &Limits, heading: f64, share: f64) -> Option<(f64, Way)> {
    let g = ctx.ground;
    let (s, c) = heading.sin_cos();
    let mut prev = probe(g, rover.x, rover.y, heading).h;
    let mut hardest = 0.0f64;
    let mut d = STEP_M;
    while d <= RECOVER_MAX_M {
        let (x, y) = (rover.x + s * d, rover.y + c * d);
        let p = probe(g, x, y, heading);
        let mat = g.material(x, y);
        let v = verdict(lim, mat, &p, prev - p.h);
        prev = p.h;
        if v.blocked() {
            return None;
        }
        let limit = lim.climb(mat);
        hardest = hardest.max((p.along.atan() / DEG / limit).clamp(0.0, 1.0));
        let steepness = p.along.hypot(p.across).atan() / DEG;
        if d >= MIN_M && steepness <= share * limit && p.step - 0.7 * p.along.abs() < 0.2 {
            let turn = wrap_pi(heading - rover.heading).abs() / DEG;
            let cost = d * (1.0 + 3.0 * hardest * hardest) + 0.15 * turn;
            let mut speed = (EASY_MS + (HARD_MS - EASY_MS) * hardest).clamp(HARD_MS, EASY_MS);
            if ctx.low_range {
                speed = speed.min(LOW_RANGE_WAY_MS);
            }
            return Some((cost, Way { x, y, dist: d, speed, low_range: ctx.low_range }));
        }
        d += STEP_M;
    }
    None
}

/// Drives the way on a copy of the rover with the real driving code: it either arrives or the way is no good.
fn drives(rover: &Rover, ctx: &DriveCtx, w: &Way) -> bool {
    let mut r = rover.clone();
    r.halt();
    let steps = (w.dist / 0.12 / DRY_STEP_S) as usize + 400;
    for _ in 0..steps {
        match r.drive_step(DRY_STEP_S, (w.x, w.y), w.speed, ctx) {
            DriveOutcome::Driving => {}
            DriveOutcome::Arrived => return r.dead.is_none(),
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chaos::Chaos;
    use crate::ground::{FnGround, Ground};

    fn ctx<'a>(g: &'a dyn Ground, chaos: &'a Chaos, low_range: bool) -> DriveCtx<'a> {
        DriveCtx { ground: g, chaos, rtg_w: 50_000.0, sensing_m: 20.0, low_range }
    }

    fn rover_on(g: &dyn Ground, x: f64, y: f64, heading_deg: f64, max_slope: f64) -> Rover {
        let mut r = Rover::new(g, x, y, heading_deg);
        r.max_slope = max_slope;
        r
    }

    /// Drives a way with the live driver, as the game does.
    fn arrives(g: &dyn Ground, chaos: &Chaos, r: &mut Rover, w: &Way) -> bool {
        let c = ctx(g, chaos, w.low_range);
        for _ in 0..200_000 {
            match r.drive_step(0.1, (w.x, w.y), w.speed, &c) {
                DriveOutcome::Driving => {}
                DriveOutcome::Arrived => return true,
                _ => return false,
            }
        }
        false
    }

    #[test]
    fn on_flat_ground_the_way_out_is_the_nearest_safe_ground_ahead() {
        let g = FnGround::flat(10.0, 0.0, 100.0);
        let chaos = Chaos::deterministic();
        let r = Rover::new(&g, 0.0, 0.0, 90.0);
        let w = way_out(&r, &ctx(&g, &chaos, false)).unwrap();
        assert!(!w.low_range);
        assert!(w.dist >= MIN_M && w.dist <= MIN_M + STEP_M, "{}", w.dist);
        assert!(w.x > 20.0 && w.y.abs() < 1.0, "it goes the way the rover faces: ({}, {})", w.x, w.y);
        assert_eq!(w.speed, EASY_MS);
    }

    #[test]
    fn a_rover_stuck_facing_a_slope_it_cannot_climb_is_led_down_to_level_ground() {
        // a 20 degree hillside above 150 m of the y axis, on which a rover that climbs 14 degrees at most is stuck
        let g = FnGround::new(10.0, 0.0, |_, y| if y > 150.0 { ((y - 150.0) * 0.364) as f32 } else { 0.0 });
        let chaos = Chaos::deterministic();
        let mut r = rover_on(&g, 0.0, 200.0, 0.0, 4.0);
        r.settle(&g);
        let w = way_out(&r, &ctx(&g, &chaos, false)).unwrap();
        assert!(!w.low_range, "the normal gear takes it downhill");
        assert!(w.y < 200.0 - MIN_M + 1.0, "downhill, to the level ground: y = {}", w.y);
        assert!(w.dist <= RECOVER_MAX_M);
        assert!(arrives(&g, &chaos, &mut r, &w), "the live driver goes there");
        assert!(r.dead.is_none() && r.health == 100.0);
    }

    #[test]
    fn a_pit_with_steep_walls_needs_the_low_range() {
        // a flat floor 10 m across inside walls of 20 degrees: the rover climbs 4 degrees on loose sand, 14 on this regolith
        // and 24 in the low range
        let g = FnGround::new(10.0, 0.0, |x, y| ((x.hypot(y) - 10.0).max(0.0) * 0.364).min(60.0) as f32);
        let chaos = Chaos::deterministic();
        let mut r = rover_on(&g, 0.0, 0.0, 0.0, 4.0);
        let w = way_out(&r, &ctx(&g, &chaos, false)).unwrap();
        assert!(w.low_range, "only the low range leaves the pit");
        assert!(w.speed <= LOW_RANGE_WAY_MS && w.speed >= HARD_MS, "{}", w.speed);
        assert!(w.dist >= MIN_M && w.dist <= RECOVER_MAX_M, "{}", w.dist);
        assert!(arrives(&g, &chaos, &mut r, &w), "and it gets out");
        assert!(r.dead.is_none());
        // a stronger rover leaves the same pit in the normal gear
        let strong = rover_on(&g, 0.0, 0.0, 0.0, 14.0);
        assert!(!way_out(&strong, &ctx(&g, &chaos, false)).unwrap().low_range);
    }

    #[test]
    fn walls_too_steep_even_for_the_low_range_leave_no_way_out() {
        let g = FnGround::new(10.0, 0.0, |x, y| ((x.hypot(y) - 8.0).max(0.0) * 1.2).min(200.0) as f32);
        let chaos = Chaos::deterministic();
        let r = Rover::new(&g, 0.0, 0.0, 0.0);
        let e = way_out(&r, &ctx(&g, &chaos, false)).unwrap_err();
        assert!(e.contains("NO WAY OUT") && !e.contains("SLOPE"), "{}", e);
        assert!(!crate::rover::is_slope_fault(&e), "a refusal is not a slope fault: the recover button does not come back for it");
    }

    #[test]
    fn a_better_climber_has_another_and_cheaper_way_than_a_weak_one() {
        // a 20 degree slope rising to the north, level south of y = 0: the weak rover (14 degrees on this regolith) can only go
        // down, the strong one (55 degrees) finds the gentle half of its limit north of it cheaper than turning round
        let g = FnGround::new(10.0, 0.0, |_, y| (y.max(0.0) * 0.364) as f32);
        let chaos = Chaos::deterministic();
        let weak = rover_on(&g, 0.0, 20.0, 0.0, 4.0);
        let strong = rover_on(&g, 0.0, 20.0, 0.0, 45.0);
        let (w, s) = (way_out(&weak, &ctx(&g, &chaos, false)).unwrap(), way_out(&strong, &ctx(&g, &chaos, false)).unwrap());
        assert!(w.y < 0.0 && !w.low_range, "the weak rover goes down to the level ground: {:?}", w);
        assert!(s.y > 40.0 && !s.low_range, "the strong rover goes on up the slope: {:?}", s);
        assert!(s.speed < EASY_MS, "and it drives the climb slower than easy ground: {}", s.speed);
        assert!(w.dist >= MIN_M && s.dist >= MIN_M && w.dist <= RECOVER_MAX_M && s.dist <= RECOVER_MAX_M);
    }

    #[test]
    fn a_long_way_up_to_a_kilometre_is_found_and_a_longer_one_is_not() {
        // a slope of 31 degrees, which only the low range climbs (34 degrees here) and which is too steep to descend or
        // to cross; level ground tops it
        let hill = |top: f64| FnGround::new(10.0, 0.0, move |_, y| (y.min(top) * 0.6009) as f32);
        let chaos = Chaos::deterministic();
        let g = hill(700.0);
        let r = rover_on(&g, 0.0, 100.0, 0.0, 14.0);
        let w = way_out(&r, &ctx(&g, &chaos, false)).unwrap();
        assert!(w.low_range && w.y > 650.0, "the only way is to the level top of the hill: {:?}", w);
        assert!(w.dist > 550.0 && w.dist <= RECOVER_MAX_M, "{}", w.dist);
        assert!(w.speed >= HARD_MS && w.speed < EASY_MS / 2.0, "a way that hard is driven slowly: {}", w.speed);

        let g = hill(1300.0);
        let r = rover_on(&g, 0.0, 100.0, 0.0, 14.0);
        let e = way_out(&r, &ctx(&g, &chaos, false)).unwrap_err();
        assert!(e.contains("NO WAY OUT"), "the top is more than a kilometre away: {}", e);
    }

    #[test]
    fn a_way_that_looks_clear_to_the_planner_but_stops_the_live_driver_is_not_offered() {
        // a wall 1 m high and 60 cm thick all round the rover at 10 m: it falls between the planner's samples (1.5 m apart, with
        // the look-ahead at 0.7 m steps), so every heading looks clear, but the driver, which looks again at every step, meets it
        let g = FnGround::new(10.0, 0.0, |x, y| if (x.hypot(y) - 10.05).abs() < 0.3 { 1.0 } else { 0.0 });
        let chaos = Chaos::deterministic();
        let r = Rover::new(&g, 0.0, 0.0, 0.0);
        let c = ctx(&g, &chaos, false);
        let ahead = Way { x: 0.0, y: 25.5, dist: 25.5, speed: EASY_MS, low_range: false };
        assert!(march(&r, &c, &r.limits(&c), 0.0, 0.5).is_some(), "the planner is fooled: the wall is thinner than its samples");
        assert!(!drives(&r, &c, &ahead), "the driver is not");
        let e = way_out(&r, &c).unwrap_err();
        assert!(e.contains("NO WAY OUT"), "so no way is offered: {}", e);
    }

    #[test]
    fn the_same_ground_gives_the_same_way_and_the_low_range_is_kept_when_the_rover_is_in_it() {
        let g = FnGround::flat(10.0, 0.0, 0.0);
        let chaos = Chaos::deterministic();
        let r = Rover::new(&g, 0.0, 0.0, 0.0);
        let normal = way_out(&r, &ctx(&g, &chaos, false)).unwrap();
        assert_eq!(normal, way_out(&r, &ctx(&g, &chaos, false)).unwrap());
        let low = way_out(&r, &ctx(&g, &chaos, true)).unwrap();
        assert!(low.low_range && low.speed <= LOW_RANGE_WAY_MS && normal.speed > low.speed, "{:?} {:?}", low, normal);
    }
}

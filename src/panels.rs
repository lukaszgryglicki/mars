//! Commands, system, objects and settings pages.

use crate::chaos::Chaos;
use crate::comms::Node;
use crate::game::*;
use crate::gfx::*;
use crate::mappage::route_length;
use crate::pages::*;
use crate::prefs::{Prefs, QUALITY_NAMES, TV_NAMES, WINDOW_SIZES};
use crate::radio;
use crate::rover::LOW_RANGE_SPEED_MS;
use crate::screens::SaveMode;
use crate::sim::{CmdState, Command};
use crate::ui::*;
use crate::units::{fmt_duration, Quantity as Q};
use crate::util::*;

const PLAN_BOX: Rect = Rect::new(4, CONTENT_Y + 4, 392, 252);
const TIMES_BOX: Rect = Rect::new(400, CONTENT_Y + 4, 396, 252);
const CMD_BOX: Rect = Rect::new(4, CONTENT_Y + 262, 792, 252);
const CMD_ROWS: usize = 13;
/// Where the columns of the command table start (from the left edge of its box) and how many characters the command and
/// the state may have.
pub(crate) const COL_SENT: i32 = 282;
pub(crate) const COL_AT_ROVER: i32 = 344;
pub(crate) const COL_BACK: i32 = 420;
pub(crate) const COL_STATE: i32 = 496;
const COMMAND_CHARS: usize = 38;
const STATE_CHARS: usize = 48;

fn state_text(s: &CmdState) -> String {
    match s {
        CmdState::Aborted(why) => format!("ABORTED: {}", why),
        s => s.label().to_string(),
    }
}

/// The two light-time columns of a command, each as (text, colour): "AT ROVER", when it gets to the rover, and "BACK TO OP",
/// when the first news of it is back with the operator, so that he knows when to expect its effect on his screens. A time
/// that is still ahead is a countdown, one that has passed is the clock of Earth (UTC). The operator has only what he can
/// work out until the news is here: the arrival at the rover is planned one light time after the sending (shown with a ~ once
/// it is past, for it is not confirmed), and the news comes one light time (`owl`) after the arrival; when that moment has
/// passed without news, the news is overdue (a link that is down holds the command and the news).
fn command_times(cmd: &Command, earth: f64, owl: f64) -> [(String, Color); 2] {
    let clock = |t: f64| (utc(t)[11..].to_string(), pal::DIM);
    let countdown = |t: f64| (format!("in {}", fmt_duration(t - earth)), pal::CYAN);
    let at_rover = match cmd.received_at(earth) {
        Some(t) => clock(t),
        None if cmd.arrive > earth => countdown(cmd.arrive),
        None => (format!("~{}", &utc(cmd.arrive)[11..]), pal::DIM),
    };
    let due = cmd.arrive + owl;
    let back = match cmd.news_at(earth) {
        Some(t) => clock(t),
        None if due > earth => countdown(due),
        None => ("overdue".to_string(), pal::AMBER),
    };
    [at_rover, back]
}

// ---------------------------------------------------------------------------------------------
// commands

pub fn commands(d: &mut Draw, g: &mut Game) {
    d.c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let pose = g.sim.view_pose();
    let owl = g.sim.owlt();
    let up = g.sim.uplink_s();
    let earth = g.sim.earth_time();
    {
        let c = &mut *d.c;
        panel(c, PLAN_BOX, "PLAN (not sent yet)");
        let mut from = (pose.lon, pose.lat);
        let mut cum = 0.0;
        for (i, w) in g.plan.iter().enumerate() {
            let y = PLAN_BOX.y + 10 + i as i32 * 13;
            let (dist, brg) = dist_bearing(from.0, from.1, w.0, w.1);
            let brg = wrap360(brg - g.grid_deg(from.0, from.1));
            cum += dist;
            let r = Rect::new(PLAN_BOX.x + 2, y - 1, PLAN_BOX.w - 4, 13);
            d.ui.add(r, Act::Row(LIST_PLAN, i));
            txt(c, PLAN_BOX.x + 8, y, &format!("{:>2}", i + 1), pal::AMBER);
            txt(c, PLAN_BOX.x + 28, y, &format!("{} {}", d.prefs.units.coord(w.1, true), d.prefs.units.coord(w.0, false)), pal::TEXT);
            txt_r(c, PLAN_BOX.right() - 8, y, &format!("{} {:03.0}\u{b0}", d.prefs.units.fmt(Q::Length, dist), brg), pal::DIM);
            from = *w;
        }
        if g.plan.is_empty() {
            for (i, l) in wrap("No waypoints yet. Click the map (F3), or press W in the camera view, to add up to 10 points the rover will drive to, one after another. Click a row here to remove its waypoint.", 60).iter().enumerate() {
                txt(c, PLAN_BOX.x + 8, PLAN_BOX.y + 12 + i as i32 * 14, l, pal::DIM);
            }
        }
        let y = PLAN_BOX.y + 142;
        let (total, _) = route_length(pose.lon, pose.lat, &g.plan);
        // the reductor drives at one fifth of the speed, whatever limit is set
        let low = g.sim.gear_commanded();
        let max_kmh = if low { LOW_RANGE_SPEED_MS * 3.6 } else { MAX_SPEED_KMH };
        let kmh = g.speed_kmh.min(max_kmh);
        txt(c, PLAN_BOX.x + 8, y, &format!("Route {}   drive time {}", d.prefs.units.fmt(Q::Length, total.max(cum)), fmt_duration(total / (kmh / 3.6))), pal::TEXT);
        txt(c, PLAN_BOX.x + 8, y + 14, &format!("Speed limit: {} km/h (max {}{})", trim_num(kmh, 2), trim_num(max_kmh, 1), if low { ", reductor" } else { "" }), pal::TEXT);
        bar(c, Rect::new(PLAN_BOX.x + 8, y + 28, 250, 10), (kmh / max_kmh) as f32, pal::CYAN);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 264, y + 24, 24, 18), "-", Act::Key(Key::Char('['), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 292, y + 24, 24, 18), "+", Act::Key(Key::Char(']'), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 320, y + 24, 64, 18), "E TYPE", Act::Row(LIST_TYPE, 0), false);
        let by = y + 46;
        d.ui.button(c, Rect::new(PLAN_BOX.x + 8, by, 118, 18), "SEND PLAN  Enter", Act::Key(Key::Enter, Mods::NONE), !g.plan.is_empty());
        d.ui.button(c, Rect::new(PLAN_BOX.x + 130, by, 80, 18), "UNDO  Bksp", Act::Key(Key::Backspace, Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 214, by, 80, 18), "CLEAR  Del", Act::Key(Key::Delete, Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 298, by, 86, 18), "ROVER STOP S", Act::Key(Key::Char('s'), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 8, by + 20, 186, 18), "SEND SPEED LIMIT  V", Act::Key(Key::Char('v'), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 198, by + 20, 186, 18), "CANCEL SELECTED  X", Act::Key(Key::Char('x'), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 8, by + 40, 186, 18), if low { "LEAVE THE REDUCTOR  T" } else { "REDUCTOR, LOW RANGE  T" }, Act::Key(Key::Char('t'), Mods::NONE), low);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 198, by + 40, 186, 18), "RECOVER (PANIC)  R", Act::Key(Key::Char('r'), Mods::NONE), g.sim.slope_fault_known());

        panel(c, TIMES_BOX, "RADIO TIMING");
        let x = TIMES_BOX.x + 8;
        let mut y = TIMES_BOX.y + 10;
        let mut line = |c: &mut Canvas, a: &str, b: &str, col: Color| {
            label_value(c, x, y, a, b, col, 228);
            y += 14;
        };
        line(c, "One-way light time (down)", &fmt_duration(owl), pal::CYAN);
        line(c, "Uplink light time now", &fmt_duration(up), pal::CYAN);
        line(c, "Command sent now reaches the rover", &utc(earth + up)[11..], pal::TEXT);
        line(c, "...and its first news is back at", &utc(earth + up + owl)[11..], pal::TEXT);
        line(c, "Round trip at least", &fmt_duration(up + owl), pal::AMBER);
        let queue = g.sim.cmds.iter().filter(|cmd| matches!(cmd.state_at(earth), CmdState::InFlight | CmdState::Received | CmdState::Executing)).count();
        line(c, "Commands in flight or running", &format!("{}", queue), pal::TEXT);
        y += 2;
        for t in [
            "Commands travel at the speed of light and wait for a radio",
            "link. AT ROVER: when it gets there. BACK TO OP: when its first",
            "news is back: you see its effect on the screens then.",
            "STOP clears the rover's queue. SPEED: the limit of later drives.",
            "CANCEL is a command too: it comes too late if the target ended.",
            "REDUCTOR (T): low range, 10 degrees more climb, at most 5",
            "km/h, one waypoint at a time, up to 1 km from the rover.",
            "RECOVER (R): the panic button: stop, find a way out in 1 km.",
            "MAST (M): all cameras 0..150 m up at 0.15 m/s; Shift+E types it.",
        ] {
            txt(c, x, y, t, pal::DIM);
            y += 13;
        }
        // the camera mast: how high the pictures show it, and the height of the next command
        let seen = g.sim.view_mast();
        let y = TIMES_BOX.bottom() - 38;
        txt(c, x, y, &format!("Camera mast seen at {} m, command: {} m", trim_num(seen, 1), trim_num(g.mast_m, 2)), pal::TEXT);
        bar(c, Rect::new(x, y + 18, 150, 10), (g.mast_m / crate::sim::MAST_MAX_M) as f32, pal::CYAN);
        c.vline(x + (seen / crate::sim::MAST_MAX_M * 150.0).round() as i32, y + 15, 16, pal::AMBER);
        d.ui.button(c, Rect::new(x + 156, y + 14, 24, 18), "-", Act::Key(Key::Char(';'), Mods::NONE), false);
        d.ui.button(c, Rect::new(x + 184, y + 14, 24, 18), "+", Act::Key(Key::Char('\''), Mods::NONE), false);
        d.ui.button(c, Rect::new(x + 212, y + 14, 50, 18), "TYPE", Act::Row(LIST_TYPE, 1), false);
        d.ui.button(c, Rect::new(x + 266, y + 14, 114, 18), "SEND MAST  M", Act::Key(Key::Char('m'), Mods::NONE), false);
    }
    // the command table
    let c = &mut *d.c;
    panel(c, CMD_BOX, "COMMANDS SENT (newest first)");
    txt(c, CMD_BOX.x + 8, CMD_BOX.y + 8, "  #  COMMAND", pal::DIM);
    txt(c, CMD_BOX.x + COL_SENT, CMD_BOX.y + 8, "SENT", pal::DIM);
    txt(c, CMD_BOX.x + COL_AT_ROVER, CMD_BOX.y + 8, "AT ROVER", pal::DIM);
    txt(c, CMD_BOX.x + COL_BACK, CMD_BOX.y + 8, "BACK TO OP", pal::DIM);
    txt(c, CMD_BOX.x + COL_STATE, CMD_BOX.y + 8, "STATE (as known on Earth)", pal::DIM);
    let n = g.sim.cmds.len();
    let first = g.cmd_sel.saturating_sub(CMD_ROWS - 1);
    for row in 0..CMD_ROWS.min(n.saturating_sub(first)) {
        let k = first + row;
        let Some(cmd) = g.sim.cmds.get(n - 1 - k) else { break };
        let y = CMD_BOX.y + 22 + row as i32 * 14;
        let r = Rect::new(CMD_BOX.x + 2, y - 1, CMD_BOX.w - 4, 14);
        if k == g.cmd_sel {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL2);
        }
        d.ui.add(r, Act::Row(LIST_CMD, k));
        let st = cmd.state_at(earth);
        let col = state_colour(st.label());
        txt(c, CMD_BOX.x + 8, y, &format!("{:>3}  {}", cmd.id, ellipsize(&cmd.kind.label(), COMMAND_CHARS)), if k == g.cmd_sel { pal::WHITE } else { pal::TEXT });
        txt(c, CMD_BOX.x + COL_SENT, y, &utc(cmd.sent)[11..], pal::DIM);
        let [(at_rover, at_col), (back, back_col)] = command_times(cmd, earth, owl);
        txt(c, CMD_BOX.x + COL_AT_ROVER, y, &at_rover, at_col);
        txt(c, CMD_BOX.x + COL_BACK, y, &back, back_col);
        let wps = cmd.route_at(earth).len();
        let progress = if wps > 0 { format!("  {}/{} wp", cmd.reached_at(earth), wps) } else { String::new() };
        txt(c, CMD_BOX.x + COL_STATE, y, &ellipsize(&format!("{}{}", state_text(st), progress), STATE_CHARS), col);
    }
    if n == 0 {
        txt(c, CMD_BOX.x + 10, CMD_BOX.y + 26, "Nothing sent yet.", pal::DIM);
    }
    // the history of the selected command
    if let Some(cmd) = n.checked_sub(1 + g.cmd_sel).and_then(|i| g.sim.cmds.get(i)) {
        let y = CMD_BOX.bottom() - 18;
        let known: Vec<String> = cmd
            .events
            .iter()
            .filter(|e| e.known <= earth)
            .map(|e| match &e.v {
                crate::sim::CmdEvent::State(s) => format!("{} {}", &utc(e.known)[11..], state_text(s)),
                crate::sim::CmdEvent::Reached(k) => format!("{} reached waypoint {}", &utc(e.known)[11..], k),
            })
            .collect();
        c.hline(CMD_BOX.x + 2, y - 4, CMD_BOX.w - 4, pal::BORDER);
        let text = format!("#{} sent {} | {}", cmd.id, &utc(cmd.sent)[11..], if known.is_empty() { "no news yet".to_string() } else { known.join(" | ") });
        txt(c, CMD_BOX.x + 8, y, &ellipsize(&text, 128), pal::DIM);
    }
}

pub fn commands_key(g: &mut Game, k: Key, m: Mods) -> bool {
    let n = g.sim.cmds.len().max(1);
    match k {
        Key::Up => g.cmd_sel = g.cmd_sel.saturating_sub(1),
        Key::Down => g.cmd_sel = (g.cmd_sel + 1).min(n - 1),
        Key::PageUp => g.cmd_sel = g.cmd_sel.saturating_sub(CMD_ROWS),
        Key::PageDown => g.cmd_sel = (g.cmd_sel + CMD_ROWS).min(n - 1),
        Key::Char(';') => g.adjust_mast(m.pace(), -1.0),
        Key::Char('\'') => g.adjust_mast(m.pace(), 1.0),
        _ => return false,
    }
    true
}

/// Keys that act on commands on any page where the plan matters (camera, map, commands).
pub fn command_key(g: &mut Game, k: Key, m: Mods) -> bool {
    // an orbiter takes no commands: the plan can be made while looking through one, and is sent from the rover
    if g.on_orbiter() && matches!(k, Key::Enter | Key::Char('s') | Key::Char('v') | Key::Char('x') | Key::Char('t') | Key::Char('m')) {
        g.say(&g.viewer_only_text());
        return true;
    }
    let result = match k {
        Key::Enter => g.send_plan().map(|id| format!("command #{} sent: it reaches the rover in {}", id, fmt_duration(g.sim.uplink_s()))),
        Key::Char('s') => g.send_stop().map(|id| format!("STOP #{} sent", id)),
        Key::Char('v') => g.send_speed().map(|id| format!("speed limit command #{} sent ({} km/h)", id, trim_num(g.speed_kmh, 2))),
        Key::Char('x') => g.cancel_selected().map(|id| format!("cancel #{} sent: it arrives later than the command it cancels", id)),
        Key::Char('t') => g.toggle_reductor(),
        Key::Char('m') => g.send_mast().map(|id| format!("camera mast command #{} sent ({} m): it reaches the rover in {}", id, trim_num(g.mast_m, 2), fmt_duration(g.sim.uplink_s()))),
        Key::Char('[') => {
            g.adjust_speed(m.pace(), -1.0);
            return true;
        }
        Key::Char(']') => {
            g.adjust_speed(m.pace(), 1.0);
            return true;
        }
        Key::Backspace => {
            g.plan.pop();
            return true;
        }
        Key::Delete => {
            g.plan.clear();
            return true;
        }
        _ => return false,
    };
    match result {
        Ok(msg) => g.say(&msg),
        Err(e) => g.say(&e),
    }
    true
}

// ---------------------------------------------------------------------------------------------
// system

pub fn system(d: &mut Draw, g: &mut Game) {
    let reading = g.reading().cloned();
    let forecast: Vec<(f64, bool)> = g.link_forecast().to_vec();
    let downloads = g.downloads();
    d.c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let Some(r) = reading else {
        txt(d.c, 20, CONTENT_Y + 20, "no telemetry yet", pal::DIM);
        return;
    };
    // an orbiter on show: its own moment, place and power; it drives nothing and takes no commands
    let orbiter = g.on_orbiter().then_some((g.vehicle, r.env.lux > 0.0));
    let rover_pose = g.sim.view_pose();
    let pose = if orbiter.is_some() { r.pose } else { rover_pose };
    // everything here is what the rover reported one light time ago, like the pose
    let (health, odometer) = (r.health, r.odometer);
    let (x, y) = g.sim.ground().to_xy(rover_pose.lon, rover_pose.lat);
    let mat = g.sim.ground().material(x, y);
    let queue = g.sim.cmds.iter().filter(|cmd| matches!(cmd.state_at(g.sim.earth_time()), CmdState::InFlight | CmdState::Received | CmdState::Executing)).count();
    let c = &mut *d.c;
    let u = &d.prefs.units;

    let power = Rect::new(4, CONTENT_Y + 4, 392, 168);
    panel(c, power, "POWER (RTG)");
    let x0 = power.x + 8;
    label_value(c, x0, power.y + 10, "RTG power level", &format!("{:.7} %", r.rtg_frac * 100.0), pal::GREEN, 150);
    label_value(c, x0, power.y + 24, "RTG electric output", &u.fmt_sig(Q::Power, r.rtg_w, crate::telemetry::RTG_OUTPUT_SIG), pal::TEXT, 150);
    label_value(c, x0, power.y + 38, "Power in use", &u.fmt(Q::Power, r.use_w), pal::TEXT, 150);
    bar(c, Rect::new(x0, power.y + 54, 370, 12), (r.use_w / r.rtg_w.max(1.0)) as f32, if r.use_w > r.rtg_w * 0.9 { pal::AMBER } else { pal::CYAN });
    txt(c, x0, power.y + 70, &format!("{:.0} % of the output is used", r.use_w / r.rtg_w.max(1.0) * 100.0), pal::DIM);
    let who = orbiter.map_or("Rover", |(n, _)| n.short());
    label_value(c, x0, power.y + 88, &format!("{} health", who), &format!("{:.0} %", health), if health < 60.0 { pal::RED } else { pal::GREEN }, 150);
    bar(c, Rect::new(x0, power.y + 104, 370, 12), health / 100.0, if health < 60.0 { pal::RED } else { pal::GREEN });
    if let Some((_, sunlit)) = orbiter {
        label_value(c, x0, power.y + 124, "Odometer", "none: it keeps to its orbit", pal::DIM, 150);
        let sun = if sunlit { "in sunlight" } else { "in the shadow of Mars" };
        label_value(c, x0, power.y + 138, "Sun on it", sun, pal::TEXT, 150);
    } else {
        label_value(c, x0, power.y + 124, "Odometer", &u.fmt(Q::Length, odometer), pal::TEXT, 150);
        label_value(c, x0, power.y + 138, "Under the wheels", crate::rover::surface_label(mat), pal::TEXT, 150);
    }
    label_value(c, x0, power.y + 152, "Power to spare", &u.fmt(Q::Power, (r.rtg_w - r.use_w).max(0.0)), pal::TEXT, 150);

    let link = Rect::new(400, CONTENT_Y + 4, 396, 168);
    let live = g.view().1;
    panel(c, link, if live { "RADIO LINK" } else { "RADIO LINK (last report)" });
    let l = &r.link;
    let rq = if live { g.radio_of(d.prefs, l.quality) } else { l.quality };
    // the rate is what the quality leaves of the real link's, never more
    let rate = l.rate_kbps * if l.quality > 0.0 { (rq / l.quality).min(1.0) } else { 0.0 };
    let x1 = link.x + 8;
    let path = if l.up() { l.route.text() } else { "NONE".to_string() };
    label_value(c, x1, link.y + 10, "Path", &ellipsize(&path, 40), link_colour(l.kind), 170);
    let quality = if live {
        format!("{:.0} %   {:.0} kbit/s   radio {:.2}", rq * 100.0, rate, d.prefs.radio)
    } else {
        format!("{:.0} %   {:.0} kbit/s   raw", rq * 100.0, rate)
    };
    label_value(c, x1, link.y + 24, "Quality", &quality, pal::TEXT, 170);
    bar(c, Rect::new(x1, link.y + 40, 370, 10), rq, if rq < 0.35 { pal::AMBER } else { pal::GREEN });
    let yn = |b: bool| if b { "yes" } else { "no" };
    match orbiter.map(|(n, _)| n) {
        Some(me) => {
            // seen from an orbiter: the other orbiter and the rover, which of them it reaches and which of them sees Earth
            let (other, el) = if me == Node::Lmo { (Node::Mpo, l.relay2_el_deg) } else { (Node::Lmo, l.relay_el_deg) };
            let other_earth = l.sees_earth[if other == Node::Lmo { 1 } else { 2 }];
            let rover_pair = if me == Node::Lmo { 0 } else { 1 };
            label_value(c, x1, link.y + 56, "Earth in the sky", &format!("az {:.0}\u{b0}  el {:+.1}\u{b0}", l.earth_az_deg, l.earth_el_deg), pal::TEXT, 170);
            label_value(c, x1, link.y + 70, &format!("Orbiter {}", other.short()), &format!("{:+.1}\u{b0}  reach {}  Earth {}", el, yn(l.pairs[2]), yn(other_earth)), pal::TEXT, 170);
            label_value(c, x1, link.y + 84, "The rover", &format!("reach {}  Earth {}", yn(l.pairs[rover_pair]), yn(l.sees_earth[0])), pal::TEXT, 170);
        }
        None => {
            label_value(c, x1, link.y + 56, "Earth in the sky", &format!("az {:.0}\u{b0}  el {:+.1}\u{b0}  terrain {:+.1}\u{b0}", l.earth_az_deg, l.earth_el_deg, l.terrain_mask_deg), pal::TEXT, 170);
            label_value(c, x1, link.y + 70, "Equatorial orbiter", &format!("{:+.1}\u{b0}  sees Earth: {}", l.relay_el_deg, yn(l.relay_sees_earth)), pal::TEXT, 170);
            label_value(c, x1, link.y + 84, "Polar orbiter", &format!("{:+.1}\u{b0}  {:.0} km  sees Earth: {}", l.relay2_el_deg, l.relay2_range_km, yn(l.relay2_sees_earth)), pal::TEXT, 170);
        }
    }
    label_value(c, x1, link.y + 98, "Sun-Earth-Mars angle", &format!("{:.1}\u{b0}", l.sep_deg), if l.sep_deg < 8.0 { pal::AMBER } else { pal::TEXT }, 170);
    let delay = if l.delay_s > 0.0 { format!("  (incl. {:.0} s relay delay)", l.delay_s) } else { String::new() };
    label_value(c, x1, link.y + 112, "Light time one way", &format!("{}{}", fmt_duration(l.owlt_s), delay), pal::CYAN, 170);
    if !l.reason.is_empty() {
        txt(c, x1, link.y + 126, &ellipsize(l.reason, 62), pal::RED);
    }
    // what is coming (a flat horizon is assumed)
    txt(c, x1, link.y + 140, "Next link changes at the rover (flat horizon):", pal::DIM);
    let shown: Vec<String> = forecast.iter().take(3).map(|(t, up)| format!("{} {}", &utc(*t)[5..16], if *up { "UP" } else { "DOWN" })).collect();
    txt(c, x1, link.y + 153, &ellipsize(&if shown.is_empty() { "none in the next 36 hours".to_string() } else { shown.join("  ") }, 62), pal::TEXT);

    let rv = Rect::new(4, CONTENT_Y + 178, 392, 166);
    panel(c, rv, orbiter.map_or("ROVER", |(n, _)| n.short()));
    let x2 = rv.x + 8;
    label_value(c, x2, rv.y + 10, "Speed", &u.fmt(Q::RoverSpeed, pose.speed as f64), pal::TEXT, 150);
    label_value(c, x2, rv.y + 24, "Heading", &format!("{:03.0}\u{b0} {}", pose.heading, compass_point(pose.heading as f64)), pal::TEXT, 150);
    label_value(c, x2, rv.y + 38, "Position", &format!("{} {}", u.coord(pose.lat, true), u.coord(pose.lon, false)), pal::TEXT, 150);
    label_value(c, x2, rv.y + 52, "Altitude", &u.fmt(Q::Length, pose.alt as f64), pal::TEXT, 150);
    if orbiter.is_some() {
        label_value(c, x2, rv.y + 66, "Speed is", "in orbit, heading of the ground track", pal::DIM, 150);
        label_value(c, x2, rv.y + 80, "Commands", "none: viewer only (O next vehicle)", pal::DIM, 150);
        label_value(c, x2, rv.y + 94, "Rover commands", &format!("{} in the pipeline", queue), pal::DIM, 150);
        label_value(c, x2, rv.y + 108, "Camera", &format!("{}  fov {}", g.cam.mode.label(), u.fov(g.cam.fov)), pal::DIM, 150);
        label_value(c, x2, rv.y + 122, "Picture", &format!("{} ms per frame", g.render_ms as i32), pal::DIM, 150);
    } else {
        label_value(c, x2, rv.y + 66, "Slope under it", &u.fmt(Q::Slope, r.slope_deg as f64), pal::TEXT, 150);
        label_value(c, x2, rv.y + 80, "Commands in the pipeline", &format!("{}", queue), pal::TEXT, 150);
        label_value(c, x2, rv.y + 94, "Speed limit set", &format!("{} km/h", trim_num(g.speed_kmh, 2)), pal::DIM, 150);
        label_value(c, x2, rv.y + 108, "Camera", &format!("{}  fov {}", g.cam.mode.label(), u.fov(g.cam.fov)), pal::DIM, 150);
        label_value(c, x2, rv.y + 122, "Picture", &format!("{} ms per frame", g.render_ms as i32), pal::DIM, 150);
        label_value(c, x2, rv.y + 136, "Terrain", if g.rebuilding() { "re-centring..." } else { "ready" }, pal::DIM, 150);
        let low = g.sim.gear_known(g.sim.earth_time());
        label_value(c, x2, rv.y + 150, "Gear", if low { "LOW RANGE (reductor)" } else { "normal" }, if low { pal::AMBER } else { pal::DIM }, 150);
    }

    let game = Rect::new(400, CONTENT_Y + 178, 396, 166);
    panel(c, game, "THIS GAME");
    let x3 = game.x + 8;
    label_value(c, x3, game.y + 10, "Randomness", &g.sim.chaos.describe(), pal::TEXT, 134);
    label_value(c, x3, game.y + 24, "Radio level", &level_text(d.prefs.radio, radio::name(d.prefs.radio)), pal::TEXT, 134);
    label_value(c, x3, game.y + 38, "Max slope (sand)", &u.fmt(Q::Slope, g.sim.max_slope()), pal::TEXT, 134);
    label_value(c, x3, game.y + 52, "Game started (Earth)", &utc(g.sim.start_e), pal::TEXT, 134);
    label_value(c, x3, game.y + 66, "Earth time now", &utc(g.sim.earth_time()), pal::TEXT, 134);
    let samples = g.history().len();
    label_value(c, x3, game.y + 80, "Telemetry samples", &format!("{} {} (every 10 s)", samples, g.vehicle.short()), pal::DIM, 134);
    label_value(c, x3, game.y + 94, "Path points", &format!("{}", g.sim.track.len()), pal::DIM, 134);
    label_value(c, x3, game.y + 108, "Real time elapsed", &fmt_duration(g.real_t), pal::DIM, 134);
    txt(c, x3, game.y + 128, "Time runs 1 s per second. Esc: menu, save, load.", pal::DIM);
    txt(c, x3, game.y + 142, "P pauses (this console only: the planet does not care).", pal::DIM);

    let dl = Rect::new(4, CONTENT_Y + 350, 792, 164);
    panel(c, dl, "5 m CTX IMAGERY AND OTHER MAP DATA");
    let here = crate::ctx::TileId::containing(rover_pose.lon, rover_pose.lat);
    let ready = here.is_some_and(|t| g.assets.geo.ctx.is_ready(t));
    let in_use = here.is_some_and(|t| g.terrain.gen.tiles.contains(t));
    let (state, colour) = if in_use {
        ("5 m imagery in use", pal::GREEN)
    } else if ready {
        ("5 m imagery has arrived: it is worked into the ground as you drive on", pal::CYAN)
    } else {
        ("not downloaded: using the Viking colour map and procedural detail", pal::AMBER)
    };
    txt(c, dl.x + 8, dl.y + 10, &format!("Tile under the rover: {}  {}", here.map_or("-".to_string(), |t| t.name()), state), colour);
    for (i, (t, text)) in downloads.iter().enumerate().take(5) {
        txt(c, dl.x + 8, dl.y + 28 + i as i32 * 14, &format!("{}  {}", t.name(), text), pal::CYAN);
    }
    let sky = g.sky_downloads();
    if let Some(a) = &sky {
        let row = downloads.len().min(5) as i32;
        let text = format!("SKY  {}: {} tile{} of the sky behind the stars at this zoom", a.what, a.tiles, if a.tiles == 1 { "" } else { "s" });
        txt(c, dl.x + 8, dl.y + 28 + row * 14, &text, pal::CYAN);
    }
    if downloads.is_empty() && sky.is_none() {
        txt(c, dl.x + 8, dl.y + 28, "No downloads running. Tiles near the rover download in the background.", pal::DIM);
    }
    let ov = match g.assets.overview_status() {
        None => "global map ready".to_string(),
        Some(s) => s,
    };
    txt(c, dl.x + 8, dl.bottom() - 30, &format!("Elevation: HRSC+MOLA 200 m   Colour: Viking MDIM 232 m   Infrared: THEMIS 100 m day and night   {}", ov), pal::DIM);
    txt(c, dl.x + 8, dl.bottom() - 16, "Data: NASA/USGS/ESA/DLR, Caltech Murray Lab CTX mosaic, NAIF SPICE, AT-HYG stars - see README.", pal::DIM);
}

// ---------------------------------------------------------------------------------------------
// objects

pub fn objects(d: &mut Draw, g: &mut Game) {
    d.c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let pose = g.sim.view_pose();
    let tv = g.sim.view_time();
    let placed = g.sim.catalog.all_at(tv, pose.lon, pose.lat);
    let total = g.sim.catalog.items.len();
    let c = &mut *d.c;
    let boxr = Rect::new(4, CONTENT_Y + 4, 792, 372);
    panel(c, boxr, &format!("MACHINES ON MARS AT THIS DATE ({} of {} exist yet)", placed.len(), total));
    txt(c, boxr.x + 8, boxr.y + 8, "NAME", pal::DIM);
    txt(c, boxr.x + 250, boxr.y + 8, "AGENCY", pal::DIM);
    txt(c, boxr.x + 330, boxr.y + 8, "KIND", pal::DIM);
    txt(c, boxr.x + 440, boxr.y + 8, "LANDED", pal::DIM);
    txt(c, boxr.x + 530, boxr.y + 8, "STATUS", pal::DIM);
    txt_r(c, boxr.right() - 92, boxr.y + 8, "DISTANCE", pal::DIM);
    txt_r(c, boxr.right() - 10, boxr.y + 8, "BEARING", pal::DIM);
    let rows = 24usize;
    let grid = g.grid_deg(pose.lon, pose.lat);
    g.obj_sel = g.obj_sel.min(placed.len().saturating_sub(1));
    let first = g.obj_sel.saturating_sub(rows - 1);
    for (row, p) in placed.iter().skip(first).take(rows).enumerate() {
        let i = first + row;
        let o = &g.sim.catalog.items[p.idx];
        let y = boxr.y + 22 + row as i32 * 14;
        let r = Rect::new(boxr.x + 2, y - 1, boxr.w - 4, 14);
        if i == g.obj_sel {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL2);
        }
        d.ui.add(r, Act::Row(LIST_OBJ, i));
        let col = if p.active { pal::GREEN } else { pal::TEXT };
        txt(c, boxr.x + 8, y, &ellipsize(&format!("{} {}", o.kind.glyph(), o.name), 40), if i == g.obj_sel { pal::WHITE } else { col });
        txt(c, boxr.x + 250, y, o.agency, pal::DIM);
        txt(c, boxr.x + 330, y, o.kind.label(), pal::DIM);
        txt(c, boxr.x + 440, y, &utc(o.t_start)[..10], pal::DIM);
        txt(c, boxr.x + 530, y, if p.active { "active" } else if o.kind.powered() { "mission ended" } else { "inert" }, col);
        txt_r(c, boxr.right() - 92, y, &d.prefs.units.fmt(Q::Length, p.dist_m), pal::TEXT);
        let bearing = wrap360(p.bearing - grid);
        txt_r(c, boxr.right() - 10, y, &format!("{:03.0}\u{b0} {}", bearing, compass_point(bearing)), pal::TEXT);
    }
    if placed.is_empty() {
        txt(c, boxr.x + 10, boxr.y + 26, "Nothing human has reached Mars at this date (the first landers arrived in 1971).", pal::DIM);
    }
    let det = Rect::new(4, CONTENT_Y + 380, 792, 134);
    panel(c, det, "SELECTED");
    if let Some(p) = placed.get(g.obj_sel) {
        let o = &g.sim.catalog.items[p.idx];
        txt(c, det.x + 8, det.y + 10, &format!("{} - {} {}", o.name, o.agency, o.kind.label()), pal::AMBER);
        txt(c, det.x + 8, det.y + 24, &format!("position {} {}{}   landed {}   age {}", d.prefs.units.coord(p.lat, true), d.prefs.units.coord(p.lon, false), if o.approx { " (approximate)" } else { "" }, &utc(o.t_start)[..10], fmt_duration(p.age_s)), pal::TEXT);
        for (i, line) in wrap(&o.note, 128).iter().take(3).enumerate() {
            txt(c, det.x + 8, det.y + 40 + i as i32 * 13, line, pal::DIM);
        }
        d.ui.button(c, Rect::new(det.x + 8, det.bottom() - 26, 170, 20), "G  go near it (waypoint)", Act::Key(Key::Char('g'), Mods::NONE), false);
        d.ui.button(c, Rect::new(det.x + 184, det.bottom() - 26, 150, 20), "M  show on the map", Act::Key(Key::Char('m'), Mods::NONE), false);
        d.ui.button(c, Rect::new(det.x + 340, det.bottom() - 26, 170, 20), "C  look at it (camera)", Act::Key(Key::Char('c'), Mods::NONE), false);
    }
}

pub fn objects_key(g: &mut Game, k: Key) -> bool {
    let pose = g.sim.view_pose();
    let tv = g.sim.view_time();
    let placed = g.sim.catalog.all_at(tv, pose.lon, pose.lat);
    let n = placed.len().max(1);
    match k {
        Key::Up => g.obj_sel = g.obj_sel.saturating_sub(1),
        Key::Down => g.obj_sel = (g.obj_sel + 1).min(n - 1),
        Key::PageUp => g.obj_sel = g.obj_sel.saturating_sub(10),
        Key::PageDown => g.obj_sel = (g.obj_sel + 10).min(n - 1),
        Key::Char('g') => {
            if let Some(p) = placed.get(g.obj_sel) {
                // stop 40 m short of it, on the side the rover comes from
                let (_, back) = dist_bearing(p.lon, p.lat, pose.lon, pose.lat);
                let (lon, lat) = destination(p.lon, p.lat, back, 40.0_f64.min(p.dist_m));
                match g.add_waypoint(lon, lat) {
                    Ok(()) => g.say("waypoint added 40 m short of it: Enter on the Map (F3) or Commands (F5) page sends the plan"),
                    Err(e) => g.say(&e),
                }
            }
        }
        Key::Char('m') | Key::Enter => {
            if let Some(p) = placed.get(g.obj_sel) {
                g.map.centre = Some((p.lon, p.lat));
                g.page = Page::Map;
            }
        }
        Key::Char('c') => {
            if let Some(p) = placed.get(g.obj_sel) {
                g.look_at_object(p);
                g.page = Page::Camera;
            }
        }
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------------------------------------
// settings

pub const ROW_UNIT_SYSTEM: usize = 0;
pub const ROW_COORDINATES: usize = 1;
/// How the field of view of the camera is written: degrees, minutes and seconds, or decimal degrees.
pub const ROW_FOV_STYLE: usize = 2;
pub const ROW_TV: usize = 3;
/// The three parameters of the world that a game started with `--allow-params-edit` can change while it runs (and no other).
pub const ROW_RANDOM: usize = 4;
pub const ROW_RADIO: usize = 5;
pub const ROW_SLOPE: usize = 6;
pub const ROW_SCANLINES: usize = 7;
pub const ROW_RESOLUTION: usize = 8;
pub const ROW_VOLUME: usize = 9;
pub const ROW_SOUND: usize = 10;
pub const ROW_WINDOW: usize = 11;
pub const ROW_FULLSCREEN: usize = 12;
/// Rows that open the list of saved games instead of changing a setting.
pub const ROW_SAVE: usize = 13;
pub const ROW_LOAD: usize = 14;
pub const FIRST_UNIT_ROW: usize = 15;
/// A row for every quantity that has units (`units::Quantity::ALL`).
pub const SETTING_ROWS: usize = FIRST_UNIT_ROW + crate::units::NQ;
/// The views of the rover and the orbiters without the air (`Prefs::no_air`): a row after the max slope that only a game
/// started with `--allow-params-edit` shows (`setting_rows`).
pub const ROW_NO_AIR: usize = SETTING_ROWS;
pub const ROW_DETAIL: usize = SETTING_ROWS + 1;
const ROW_H: i32 = 16;

fn row_height(prefs: &Prefs) -> i32 {
    if prefs.params_edit { 15 } else { ROW_H }
}

/// The rows of the settings in the order they are shown: the row without the air only with `--allow-params-edit`.
pub fn setting_rows(prefs: &Prefs) -> Vec<usize> {
    let mut rows: Vec<usize> = (0..SETTING_ROWS).collect();
    if prefs.params_edit {
        rows.insert(ROW_SLOPE + 1, ROW_NO_AIR);
        rows.insert(ROW_SLOPE + 2, ROW_DETAIL);
    }
    rows
}

/// What a click or a key on a locked parameter says.
pub const LOCKED_TEXT: &str = "the random level, the radio level and the max slope are locked: start the game with --allow-params-edit to change them";

/// Where the buttons of a number start in a row of the settings, from the left edge of the panel; the text of the value
/// ends before it.
pub const SET_BUTTONS_X: i32 = 394;

/// Whether a row of the settings has the buttons that step and type its number: the rows that can be typed, except the
/// volume when the game was started without sound.
pub fn has_number_buttons(prefs: &Prefs, row: usize) -> bool {
    crate::entry::Target::of_row(row).is_some() && !(row == ROW_VOLUME && prefs.no_sound)
}

/// The list of saved games that a row of the settings opens, if it is one of the two rows that do.
pub fn save_row(row: usize) -> Option<SaveMode> {
    match row {
        ROW_SAVE => Some(SaveMode::Save),
        ROW_LOAD => Some(SaveMode::Load),
        _ => None,
    }
}

/// Whether a row is one of the three parameters of the world, which stay as they are unless the game was started with
/// `--allow-params-edit`.
pub fn locked(prefs: &Prefs, row: usize) -> bool {
    matches!(row, ROW_RANDOM | ROW_RADIO | ROW_SLOPE | ROW_DETAIL) && !prefs.params_edit
}

/// A level as a row shows it: the number with its word.
fn level_text(level: f32, name: &str) -> String {
    format!("{}  {}", crate::prefs::level_text(level), name)
}

/// The camera picture size setting as text: the preset with its pixels, `auto` with the range it moves in.
fn camera_resolution_text(quality: u8) -> String {
    let (w, h) = RESOLUTIONS[RESOLUTIONS.len() - 1];
    match quality as usize % (RESOLUTIONS.len() + 1) {
        0 => format!("auto, up to {}x{}", w, h),
        q if q < QUALITY_NAMES.len() => format!("{} {}x{}", QUALITY_NAMES[q], RESOLUTIONS[q - 1].0, RESOLUTIONS[q - 1].1),
        q => format!("{}x{}", RESOLUTIONS[q - 1].0, RESOLUTIONS[q - 1].1),
    }
}

/// A row of the settings as (name, value). `random` is the random level of the game and `slope` its max slope, which are
/// not preferences.
pub fn setting_text(prefs: &Prefs, random: f32, slope: f64, row: usize) -> (String, String) {
    match row {
        ROW_UNIT_SYSTEM => ("Unit system".to_string(), prefs.units.system().name().to_string()),
        ROW_COORDINATES => ("Coordinates".to_string(), prefs.units.coord_style().name().to_string()),
        ROW_FOV_STYLE => ("Field of view".to_string(), prefs.units.fov_style().name().to_string()),
        ROW_TV => ("Old-TV picture effect".to_string(), TV_NAMES[prefs.tv as usize % TV_NAMES.len()].to_string()),
        ROW_RANDOM => ("Random level (0 fixed, 2 most)".to_string(), level_text(random, Chaos::level_name(random))),
        ROW_RADIO => ("Radio level (0 ideal, 2 rescue)".to_string(), level_text(prefs.radio, radio::name(prefs.radio))),
        ROW_SLOPE => ("Max slope (4 hard, 60 extreme)".to_string(), format!("{}\u{b0}  {}", crate::setup::slope_text(slope), crate::setup::slope_name(slope))),
        ROW_DETAIL => ("Useful view time for detail".into(), format!("{:.2} seconds", prefs.detail_use_time_s)),
        ROW_NO_AIR => ("Atmosphere in the views".to_string(), if prefs.no_air() { "off  (NO ATMOSPHERE)" } else { "on" }.to_string()),
        ROW_SCANLINES => ("Scan lines".to_string(), if prefs.scanlines { "on" } else { "off" }.to_string()),
        ROW_RESOLUTION => ("Camera resolution".to_string(), camera_resolution_text(prefs.quality)),
        ROW_VOLUME => ("Sound volume".to_string(), if prefs.no_sound { prefs.sound_text().to_string() } else { prefs.volume_text() }),
        ROW_SOUND => ("Sound".to_string(), prefs.sound_text().to_string()),
        ROW_WINDOW => {
            let (w, h) = prefs.window_size();
            ("Window size".to_string(), format!("{}x{}", w, h))
        }
        ROW_FULLSCREEN => ("Full screen (F11)".to_string(), if prefs.fullscreen { "on" } else { "off" }.to_string()),
        ROW_SAVE => ("Save game".to_string(), "Enter: choose a slot (F9 saves now)".to_string()),
        ROW_LOAD => ("Load game".to_string(), "Enter: choose a saved game".to_string()),
        n => {
            let q = Q::ALL[n - FIRST_UNIT_ROW];
            (format!("Unit of: {}", q.name()), prefs.units.label(q).to_string())
        }
    }
}

/// The help beside the settings: lines of at most 47 characters.
const SETTINGS_HELP: &[&str] = &[
    "Up/Down: choose; Left/Right, click or [-] [+]",
    "change it. Shift: big steps, Ctrl: tiny ones.",
    "Enter, [TYPE] or E: type the number itself.",
    "Save/Load game: Enter or click. F9 saves now.",
    "Volume keys: , lower   . raise   / mute",
    "",
    "Units default to metric with the best fitting",
    "prefix (5e-8 Sv/h is shown as 50 nSv/h).",
    "Switching the system resets the single units.",
    "",
    "Old-TV effect is a display taste: off hides the",
    "snow and torn lines that a poor link causes.",
    "",
    "Radio level: 0 is an ideal link, no effects at",
    "all (the best view of the stars); 1 is the game",
    "as it was made; 2 is a rescue mode, the links",
    "are nearly gone. The quality keeps changing,",
    "more where the random level is higher.",
    "",
    "Random level: 0 is the same world every time,",
    "1 the default, 2 the most random.",
    "Max slope: the steepest climb on loose sand,",
    "4 (hard) to 60 degrees, 14 by default; other",
    "ground follows.",
    "",
    "All three are chosen at the start and kept by",
    "a saved game; they are locked unless the game",
    "was started with --allow-params-edit. A step",
    "is 0.01 (slope 0.1): Shift x10, Ctrl x0.1.",
    "",
    "Camera auto adapts to frame rate and size.",
    "Useful view time predicts whether detail",
    "will stay visible during motion.",
];

pub fn settings(d: &mut Draw, g: &mut Game) {
    d.c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let c = &mut *d.c;
    let boxr = Rect::new(4, CONTENT_Y + 4, 480, 508);
    panel(c, boxr, "SETTINGS");
    let rows = setting_rows(d.prefs);
    let height = row_height(d.prefs);
    let gap = if rows.len() > SETTING_ROWS { 0 } else { 10 };
    for (i, &row) in rows.iter().enumerate() {
        let y = boxr.y + 12 + i as i32 * height + if (FIRST_UNIT_ROW..SETTING_ROWS).contains(&row) { gap } else { 0 };
        let r = Rect::new(boxr.x + 4, y - 3, boxr.w - 8, height - 1);
        if row == g.set_sel {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL2);
        }
        d.ui.add(r, Act::Row(LIST_SET, row));
        let (name, value) = setting_text(d.prefs, g.sim.chaos.level(), g.sim.max_slope(), row);
        txt(c, boxr.x + 12, y, &name, if row == g.set_sel { pal::WHITE } else { pal::DIM });
        let fixed = locked(d.prefs, row);
        let shown = if fixed {
            format!("  {}  (locked)", value)
        } else if save_row(row).is_some() {
            format!("[ {} ]", value)
        } else {
            format!("< {} >", value)
        };
        txt(c, boxr.x + 230, y, &shown, if row == g.set_sel { pal::AMBER } else if fixed { pal::DIM } else { pal::TEXT });
        // a number has buttons too: a step down, a step up (Shift and Ctrl change their size) and typing it
        if !fixed && has_number_buttons(d.prefs, row) {
            for (kind, (label, dx, w)) in [("-", 0, 20), ("+", 24, 20), ("TYPE", 48, 36)].into_iter().enumerate() {
                d.ui.button(c, Rect::new(boxr.x + SET_BUTTONS_X + dx, y - 2, w, 14), label, Act::Row(LIST_SET_BTN, row * 3 + kind), false);
            }
        }
    }
    let help = Rect::new(490, CONTENT_Y + 4, 306, 508);
    panel(c, help, "HELP");
    let mut y = help.y + 12;
    for line in SETTINGS_HELP {
        txt(c, help.x + 10, y, line, pal::DIM);
        y += 14;
    }
    y += 14;
    let (text, colour) = if d.prefs.params_edit { ("PARAMETER EDITING IS ON (--allow-params-edit)", pal::AMBER) } else { ("Parameter editing is off.", pal::DIM) };
    txt(c, help.x + 10, y, text, colour);
}

/// Changes a setting: `dir` is +1/-1 (or 0 to toggle/advance), `pace` the size of the step of a number (Shift coarse, Ctrl
/// fine). The two parameters of the world stay as they are unless the game was started with `--allow-params-edit`; the
/// random level belongs to the game and changes in `edit_setting`.
pub fn change_setting(prefs: &mut Prefs, row: usize, dir: i32, pace: Pace) {
    let step = |v: u8, n: u8| -> u8 { ((v as i32 + if dir == 0 { 1 } else { dir }).rem_euclid(n as i32)) as u8 };
    match row {
        _ if locked(prefs, row) => {}
        ROW_UNIT_SYSTEM => prefs.units.cycle_system(),
        ROW_COORDINATES => prefs.units.cycle_coord_style(),
        ROW_FOV_STYLE => prefs.units.cycle_fov_style(),
        ROW_TV => prefs.tv = step(prefs.tv, TV_NAMES.len() as u8),
        ROW_RADIO => prefs.radio = radio::step(prefs.radio, dir, pace),
        ROW_SCANLINES => prefs.scanlines = !prefs.scanlines,
        ROW_RESOLUTION => prefs.quality = step(prefs.quality, RESOLUTIONS.len() as u8 + 1),
        // with --no-sound there is no sound to change, and the saved settings stay as they are
        ROW_VOLUME | ROW_SOUND if prefs.no_sound => {}
        ROW_VOLUME => prefs.step_volume(if dir == 0 { 1 } else { dir }, pace),
        ROW_SOUND => prefs.muted = !prefs.muted,
        ROW_WINDOW => prefs.size = step(prefs.size, WINDOW_SIZES.len() as u8),
        ROW_FULLSCREEN => prefs.fullscreen = if dir == 0 { !prefs.fullscreen } else { dir > 0 },
        ROW_DETAIL => {
            let step = pace.pick(1.0, 5.0, 100.0) * if dir < 0 { -1.0 } else { 1.0 };
            prefs.detail_use_time_s = ((prefs.detail_use_time_s * 100.0).round() + step).clamp(0.0, 6000.0) / 100.0;
        }
        ROW_NO_AIR => prefs.no_atmosphere = prefs.params_edit && !prefs.no_atmosphere,
        ROW_RANDOM | ROW_SLOPE | ROW_SAVE | ROW_LOAD => {}
        n => {
            if let Some(q) = Q::ALL.get(n - FIRST_UNIT_ROW) {
                prefs.units.cycle(*q);
            }
        }
    }
}

/// A key or a click on a row of the settings (`dir` and `pace` as for `change_setting`). It is also the one place where the
/// game itself changes: its random level and its max slope, when the game was started with `--allow-params-edit`. A locked
/// parameter says so.
pub fn edit_setting(g: &mut Game, prefs: &mut Prefs, row: usize, dir: i32, pace: Pace) {
    if locked(prefs, row) {
        g.say(LOCKED_TEXT);
    } else if row == ROW_RANDOM {
        g.set_random_level(radio::step(g.sim.chaos.level(), dir, pace));
    } else if row == ROW_SLOPE {
        g.set_max_slope(crate::setup::step_slope(g.sim.max_slope(), dir, pace));
    } else {
        change_setting(prefs, row, dir, pace);
    }
}

/// How a key changes the selected setting: -1 and +1 for Left and Right, 0 (advance or toggle) for Enter and Space.
fn setting_step(k: Key) -> Option<i32> {
    match k {
        Key::Left => Some(-1),
        Key::Right => Some(1),
        Key::Enter | Key::Space => Some(0),
        _ => None,
    }
}

/// How a mouse click on a setting changes it: the right button goes back, the left one advances or toggles.
pub fn click_step(button: u8) -> i32 {
    if button == 3 {
        -1
    } else {
        0
    }
}

pub fn settings_key(g: &mut Game, prefs: &mut Prefs, k: Key, m: Mods) -> bool {
    let rows = setting_rows(prefs);
    let at = rows.iter().position(|r| *r == g.set_sel).unwrap_or(0);
    match k {
        Key::Up => g.set_sel = rows[(at + rows.len() - 1) % rows.len()],
        Key::Down => g.set_sel = rows[(at + 1) % rows.len()],
        _ => match setting_step(k) {
            Some(dir) => {
                let row = g.set_sel;
                edit_setting(g, prefs, row, dir, m.pace())
            }
            None => return false,
        },
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rover::SLOPE_DEFAULT_DEG;

    /// The row texts of the tests that do not care about the max slope of the game.
    fn setting_text(prefs: &Prefs, random: f32, row: usize) -> (String, String) {
        super::setting_text(prefs, random, SLOPE_DEFAULT_DEG, row)
    }

    /// A step at the plain pace, which is the one of a key without Shift or Ctrl.
    fn change_setting(prefs: &mut Prefs, row: usize, dir: i32) {
        super::change_setting(prefs, row, dir, Pace::Normal)
    }

    #[test]
    fn settings_change_and_wrap() {
        let mut p = Prefs::default();
        let before = p.tv;
        change_setting(&mut p, ROW_TV, 1);
        assert_eq!(p.tv, (before + 1) % 5);
        change_setting(&mut p, ROW_TV, -1);
        assert_eq!(p.tv, before);
        p.tv = 0;
        change_setting(&mut p, ROW_TV, -1);
        assert_eq!(p.tv, 4);
        change_setting(&mut p, ROW_TV, 1);
        change_setting(&mut p, ROW_TV, 1);
        assert_eq!(setting_text(&p, 1.0, ROW_TV).1, "very light", "after off comes the very light effect");
        change_setting(&mut p, ROW_SCANLINES, 0);
        assert!(!p.scanlines);
        for _ in 0..120 {
            change_setting(&mut p, ROW_VOLUME, 1);
        }
        assert_eq!(p.volume, 1.0);
        for _ in 0..120 {
            change_setting(&mut p, ROW_VOLUME, -1);
        }
        assert_eq!(p.volume, 0.0);
        change_setting(&mut p, ROW_SOUND, 0);
        assert!(p.muted);
        let before = p.units.label(Q::Pressure);
        change_setting(&mut p, FIRST_UNIT_ROW + Q::ALL.iter().position(|q| *q == Q::Pressure).unwrap(), 1);
        assert_ne!(p.units.label(Q::Pressure), before);
        for row in 0..SETTING_ROWS {
            let (name, value) = setting_text(&p, 1.0, row);
            assert!(!name.is_empty() && !value.is_empty(), "row {}", row);
        }
        assert_eq!(SETTING_ROWS, FIRST_UNIT_ROW + Q::ALL.len(), "a row for every unit");
    }

    #[test]
    fn the_volume_row_steps_by_a_percent_five_when_coarse_and_a_tenth_when_finest() {
        let mut p = Prefs::default();
        assert_eq!(setting_text(&p, 1.0, ROW_VOLUME).1, "70 %");
        change_setting(&mut p, ROW_VOLUME, 1);
        assert_eq!(setting_text(&p, 1.0, ROW_VOLUME).1, "71 %");
        super::change_setting(&mut p, ROW_VOLUME, 1, Pace::Coarse);
        assert_eq!(setting_text(&p, 1.0, ROW_VOLUME).1, "76 %");
        super::change_setting(&mut p, ROW_VOLUME, -1, Pace::Fine);
        assert_eq!(setting_text(&p, 1.0, ROW_VOLUME).1, "75.9 %", "a tenth of a percent shows its decimal");
        super::change_setting(&mut p, ROW_VOLUME, 0, Pace::Normal);
        assert_eq!(setting_text(&p, 1.0, ROW_VOLUME).1, "76.9 %", "Enter and a click are a plain step up");
    }

    #[test]
    fn the_radio_level_steps_by_hundredths_and_goes_round_the_notches_where_parameters_can_be_edited() {
        let mut p = Prefs { params_edit: true, ..Prefs::default() };
        assert_eq!(setting_text(&p, 1.0, ROW_RADIO), ("Radio level (0 ideal, 2 rescue)".to_string(), "1.000  normal".to_string()));
        change_setting(&mut p, ROW_RADIO, -1);
        assert_eq!(setting_text(&p, 1.0, ROW_RADIO).1, "0.990  normal");
        super::change_setting(&mut p, ROW_RADIO, -1, Pace::Coarse);
        assert_eq!(setting_text(&p, 1.0, ROW_RADIO).1, "0.890  clear", "Shift: a tenth");
        super::change_setting(&mut p, ROW_RADIO, 1, Pace::Fine);
        assert_eq!(setting_text(&p, 1.0, ROW_RADIO).1, "0.891  clear", "Ctrl: a thousandth");
        for _ in 0..20 {
            super::change_setting(&mut p, ROW_RADIO, -1, Pace::Coarse);
        }
        assert_eq!((p.radio, setting_text(&p, 1.0, ROW_RADIO).1.as_str()), (0.0, "0.000  ideal"), "Left stops at the ideal link");
        change_setting(&mut p, ROW_RADIO, 0);
        assert_eq!(p.radio, 0.5, "Enter or a click goes to the next notch");
        for _ in 0..30 {
            super::change_setting(&mut p, ROW_RADIO, 1, Pace::Coarse);
        }
        assert_eq!((p.radio, setting_text(&p, 1.0, ROW_RADIO).1.as_str()), (2.0, "2.000  rescue mode"), "Right stops at the rescue mode");
        change_setting(&mut p, ROW_RADIO, click_step(1));
        assert_eq!(p.radio, 0.0, "a click after the last notch starts again");
        change_setting(&mut p, ROW_RADIO, click_step(3));
        assert_eq!(p.radio, 0.0, "the right button steps back");
        // the other rows are where they were: the picture effect, the scan lines and the camera follow it
        assert_eq!(setting_text(&p, 1.0, ROW_TV).0, "Old-TV picture effect");
        assert_eq!(setting_text(&p, 1.0, ROW_SCANLINES).0, "Scan lines");
        // a level that is not a tenth shows all its digits
        p.radio = 0.755;
        assert_eq!(setting_text(&p, 1.0, ROW_RADIO).1, "0.755  clear");
    }

    #[test]
    fn the_random_level_row_shows_the_level_of_the_game_and_the_preferences_never_change_it() {
        let p = Prefs { params_edit: true, ..Prefs::default() };
        assert_eq!(setting_text(&p, 1.0, ROW_RANDOM), ("Random level (0 fixed, 2 most)".to_string(), "1.000  default".to_string()));
        assert_eq!(setting_text(&p, 0.0, ROW_RANDOM).1, "0.000  deterministic");
        assert_eq!(setting_text(&p, 0.755, ROW_RANDOM).1, "0.755  partly random");
        assert_eq!(setting_text(&p, 1.95, ROW_RANDOM).1, "1.950  most random");
        assert_eq!(setting_text(&p, 2.0, ROW_RANDOM).1, "2.000  extreme");
        let mut q = p.clone();
        for dir in [-1, 0, 1, click_step(1), click_step(3)] {
            change_setting(&mut q, ROW_RANDOM, dir);
        }
        assert_eq!((q.to_text(), q.radio), (p.to_text(), p.radio), "the level belongs to the game: see edit_setting");
    }

    #[test]
    fn the_random_and_radio_levels_and_the_max_slope_are_locked_unless_the_game_allows_editing_parameters() {
        let mut p = Prefs::default();
        assert!(!p.params_edit, "off by default");
        assert_eq!((0..SETTING_ROWS).filter(|r| locked(&p, *r)).collect::<Vec<_>>(), [ROW_RANDOM, ROW_RADIO, ROW_SLOPE], "only those three rows");
        let before = (p.to_text(), p.radio);
        for row in [ROW_RANDOM, ROW_RADIO, ROW_SLOPE] {
            for dir in [-1, 0, 1, click_step(1), click_step(3)] {
                change_setting(&mut p, row, dir);
            }
        }
        assert_eq!((p.to_text(), p.radio), before, "a locked radio level stays as it is");
        // everything else is free in either mode
        let (tv, scan) = (p.tv, p.scanlines);
        change_setting(&mut p, ROW_TV, 1);
        change_setting(&mut p, ROW_SCANLINES, 0);
        assert_eq!((p.tv, p.scanlines), ((tv + 1) % 5, !scan));
        p.params_edit = true;
        assert!((0..SETTING_ROWS).all(|r| !locked(&p, r)), "nothing is locked in the editing mode");
        change_setting(&mut p, ROW_RADIO, 1);
        assert_eq!(p.radio, 1.01);
    }

    #[test]
    fn the_max_slope_row_shows_the_climb_ability_of_the_game_and_the_lock_message_names_all_three_parameters() {
        let p = Prefs::default();
        let text = |deg: f64| super::setting_text(&p, 1.0, deg, ROW_SLOPE);
        assert_eq!(text(14.0), ("Max slope (4 hard, 60 extreme)".to_string(), "14\u{b0}  default".to_string()));
        assert_eq!(text(4.0).1, "4\u{b0}  harder");
        assert_eq!(text(33.5).1, "33.5\u{b0}  extreme");
        assert_eq!(text(60.0).1, "60\u{b0}  extreme");
        // the game's own value is shown, whatever the preferences remember for the next game
        let q = Prefs { slope: 45.0, ..Prefs::default() };
        assert_eq!(super::setting_text(&q, 1.0, 20.0, ROW_SLOPE).1, "20\u{b0}  stronger");
        for word in ["random level", "radio level", "max slope", "--allow-params-edit"] {
            assert!(LOCKED_TEXT.contains(word), "{}", word);
        }
        assert!(["Radio level", "Random level", "Max slope", "All three are chosen at the start", "locked unless"].iter().all(|w| SETTINGS_HELP.iter().any(|l| l.contains(w))));
    }

    #[test]
    fn the_help_beside_the_settings_fits_its_panel() {
        // the panel is 306 px wide with 10 px on each side, a character is 6 px; 14 px a line in a panel 508 px high
        assert!(SETTINGS_HELP.iter().all(|l| l.chars().count() <= 47), "{:?}", SETTINGS_HELP.iter().find(|l| l.chars().count() > 47));
        assert!(12 + (SETTINGS_HELP.len() as i32 + 2) * 14 <= 508, "{} lines and the state of the editing mode", SETTINGS_HELP.len());
        assert!(SETTINGS_HELP.iter().any(|l| l.contains("--allow-params-edit")));
    }

    #[test]
    fn saving_and_loading_are_rows_of_the_settings_that_change_nothing_themselves() {
        assert_eq!(save_row(ROW_SAVE), Some(SaveMode::Save));
        assert_eq!(save_row(ROW_LOAD), Some(SaveMode::Load));
        assert!((0..SETTING_ROWS).filter(|r| save_row(*r).is_some()).count() == 2);
        assert_eq!(setting_text(&Prefs::default(), 1.0, ROW_SAVE).0, "Save game");
        assert_eq!(setting_text(&Prefs::default(), 1.0, ROW_LOAD).0, "Load game");
        let mut p = Prefs::default();
        let before = p.to_text();
        for row in [ROW_SAVE, ROW_LOAD] {
            for dir in [-1, 0, 1] {
                change_setting(&mut p, row, dir);
            }
        }
        assert_eq!(p.to_text(), before);
        // all rows fit in the panel (the units are set off by a gap), each in a row of its own
        let last = 12 + (SETTING_ROWS as i32 - 1) * ROW_H + 10;
        assert!(last + ROW_H <= 508, "the last row ends at {} of 508", last + ROW_H);
    }

    #[test]
    fn the_row_without_the_air_is_only_in_the_editing_mode_after_the_max_slope_and_turns_on_only_there() {
        let mut p = Prefs::default();
        assert_eq!(setting_rows(&p), (0..SETTING_ROWS).collect::<Vec<_>>(), "no row without --allow-params-edit");
        for dir in [0, 1, -1] {
            change_setting(&mut p, ROW_NO_AIR, dir);
            assert!(!p.no_atmosphere && !p.no_air(), "nothing turns it on without the switch: {}", dir);
        }
        p.params_edit = true;
        let rows = setting_rows(&p);
        assert_eq!(rows.len(), SETTING_ROWS + 2);
        assert_eq!(rows[ROW_SLOPE + 1], ROW_NO_AIR, "after the max slope");
        assert_eq!(setting_text(&p, 1.0, ROW_NO_AIR), ("Atmosphere in the views".to_string(), "on".to_string()));
        for (dir, on) in [(0, true), (1, false), (-1, true), (click_step(3), false)] {
            change_setting(&mut p, ROW_NO_AIR, dir);
            assert_eq!(p.no_air(), on, "{}", dir);
        }
        change_setting(&mut p, ROW_NO_AIR, 0);
        assert_eq!(setting_text(&p, 1.0, ROW_NO_AIR).1, "off  (NO ATMOSPHERE)");
        assert!(!locked(&p, ROW_NO_AIR) && !has_number_buttons(&p, ROW_NO_AIR) && save_row(ROW_NO_AIR).is_none());
        // the extra row takes the place of the gap before the units: all of them fit
        assert!(12 + rows.len() as i32 * row_height(&p) <= 508, "the last row ends at {} of 508", 12 + rows.len() as i32 * row_height(&p));
        p.params_edit = false;
        assert!(!p.no_air(), "off without the switch whatever the flag says");
        assert_eq!(setting_text(&p, 1.0, ROW_NO_AIR).1, "on");
    }

    #[test]
    fn the_window_size_and_full_screen_are_settings() {
        let mut p = Prefs::default();
        assert_eq!(setting_text(&p, 1.0, ROW_WINDOW), ("Window size".to_string(), "800x600".to_string()));
        let mut seen = Vec::new();
        for _ in 0..WINDOW_SIZES.len() {
            change_setting(&mut p, ROW_WINDOW, 1);
            seen.push(setting_text(&p, 1.0, ROW_WINDOW).1);
        }
        assert_eq!(seen, ["1024x768", "1600x1200", "2048x1536", "400x300", "512x384", "640x480", "800x600"], "forward goes up to 2048x1536 and wraps to the smallest");
        change_setting(&mut p, ROW_WINDOW, -1);
        assert_eq!(setting_text(&p, 1.0, ROW_WINDOW).1, "640x480");
        for _ in 0..3 {
            change_setting(&mut p, ROW_WINDOW, -1);
        }
        assert_eq!(setting_text(&p, 1.0, ROW_WINDOW).1, "2048x1536", "backward wraps from the smallest to the largest");

        assert_eq!(setting_text(&p, 1.0, ROW_FULLSCREEN), ("Full screen (F11)".to_string(), "off".to_string()));
        change_setting(&mut p, ROW_FULLSCREEN, 1);
        assert!(p.fullscreen);
        assert_eq!(setting_text(&p, 1.0, ROW_FULLSCREEN).1, "on");
        // a held arrow key repeats: Right keeps full screen on, Left keeps it off; Enter, Space and a click toggle
        change_setting(&mut p, ROW_FULLSCREEN, 1);
        assert!(p.fullscreen, "Right twice");
        change_setting(&mut p, ROW_FULLSCREEN, -1);
        change_setting(&mut p, ROW_FULLSCREEN, -1);
        assert!(!p.fullscreen, "Left twice");
        change_setting(&mut p, ROW_FULLSCREEN, 0);
        assert!(p.fullscreen);
        change_setting(&mut p, ROW_FULLSCREEN, 0);
        assert!(!p.fullscreen);
        assert_eq!([Key::Left, Key::Right, Key::Enter, Key::Space, Key::Escape].map(setting_step), [Some(-1), Some(1), Some(0), Some(0), None]);
        // a left click on the row toggles, so a second click leaves full screen again; the right button never switches it on
        let mut q = Prefs::default();
        change_setting(&mut q, ROW_FULLSCREEN, click_step(1));
        assert!(q.fullscreen);
        change_setting(&mut q, ROW_FULLSCREEN, click_step(1));
        assert!(!q.fullscreen);
        change_setting(&mut q, ROW_FULLSCREEN, click_step(3));
        assert!(!q.fullscreen);
    }

    #[test]
    fn the_camera_resolution_names_its_pixels_and_never_exceeds_the_largest_picture() {
        let mut p = Prefs::default();
        let texts: Vec<String> = (0..=RESOLUTIONS.len() as u8)
            .map(|q| {
                p.quality = q;
                setting_text(&p, 1.0, ROW_RESOLUTION).1
            })
            .collect();
        assert_eq!(texts, ["auto, up to 2048x1075", "low 320x168", "medium 480x252", "high 640x336", "800x420", "1024x538", "1280x672", "1536x806", "1600x840", "2048x1075"]);
        assert!(RESOLUTIONS.iter().all(|&(w, h)| w <= 2048 && h <= 1075), "the largest camera picture fills the largest window pixel for pixel");
        assert!(RESOLUTIONS.iter().all(|&(w, h)| (w as i64 * 21 - h as i64 * 40).abs() <= 20), "all are of the shape of the 800x420 picture they are shown in");
        assert!(RESOLUTIONS.windows(2).all(|r| r[0].0 < r[1].0));
        // the settings go round all of them
        p.quality = RESOLUTIONS.len() as u8;
        change_setting(&mut p, ROW_RESOLUTION, 1);
        assert_eq!(p.quality, 0);
        change_setting(&mut p, ROW_RESOLUTION, -1);
        assert_eq!(setting_text(&p, 1.0, ROW_RESOLUTION).1, "2048x1075");
    }

    #[test]
    fn with_no_sound_the_sound_rows_say_so_and_change_nothing() {
        let mut p = Prefs { no_sound: true, ..Prefs::default() };
        assert_eq!(setting_text(&p, 1.0, ROW_VOLUME).1, "off (--no-sound)");
        assert_eq!(setting_text(&p, 1.0, ROW_SOUND).1, "off (--no-sound)");
        let before = p.to_text();
        for dir in [-1, 0, 1] {
            change_setting(&mut p, ROW_VOLUME, dir);
            change_setting(&mut p, ROW_SOUND, dir);
        }
        assert_eq!(p.to_text(), before, "the saved settings do not change while there is no sound to set");
        p.no_sound = false;
        assert_eq!(setting_text(&p, 1.0, ROW_VOLUME).1, "70 %");
        assert_eq!(setting_text(&p, 1.0, ROW_SOUND).1, "on");
        change_setting(&mut p, ROW_SOUND, 0);
        assert!(p.muted);
    }

    #[test]
    fn command_states_read_naturally() {
        assert_eq!(state_text(&CmdState::Executing), "EXECUTING");
        assert_eq!(state_text(&CmdState::Aborted("SLIPPING".into())), "ABORTED: SLIPPING");
    }

    /// A STOP that was sent at `sent` and reaches the rover one light time (`owl`) later; `news` is the Earth time at which
    /// the news that the rover has it reaches the operator (None: it never does, the link is down).
    fn stop_sent(sent: f64, owl: f64, news: Option<f64>) -> Command {
        use crate::sim::{CmdEvent, CmdKind, Stamped};
        let mut events = vec![Stamped { t: sent, known: sent, v: CmdEvent::State(CmdState::InFlight) }];
        if let Some(known) = news {
            events.push(Stamped { t: sent + owl, known, v: CmdEvent::State(CmdState::Received) });
        }
        Command { id: 1, kind: CmdKind::Stop, sent, arrive: sent + owl, events }
    }

    #[test]
    fn the_command_table_counts_down_to_the_rover_and_back_to_the_operator() {
        let (sent, owl) = (1_615_000_000.0, 780.0);
        let clock = |t: f64| (utc(t)[11..].to_string(), pal::DIM);
        let planned = |t: f64| (format!("~{}", &utc(t)[11..]), pal::DIM);
        let ahead = |s: &str| (s.to_string(), pal::CYAN);
        let c = stop_sent(sent, owl, Some(sent + 2.0 * owl));
        // just sent: the rover has it one light time from now, and the news is back at the operator two light times from now
        assert_eq!(command_times(&c, sent, owl), [ahead("in 13m 00s"), ahead("in 26m 00s")]);
        assert_eq!(command_times(&c, sent + 300.0, owl), [ahead("in 8m 00s"), ahead("in 21m 00s")]);
        // it is at the rover, which the operator cannot know yet: the planned time of its arrival (with a ~), the news a countdown
        assert_eq!(command_times(&c, sent + 900.0, owl), [planned(sent + owl), ahead("in 11m 00s")]);
        // the first news is here, and both columns say when: the clock of Earth
        assert_eq!(command_times(&c, sent + 2.0 * owl, owl), [clock(sent + owl), clock(sent + 2.0 * owl)]);
        assert_eq!(command_times(&c, sent + 5000.0, owl), [clock(sent + owl), clock(sent + 2.0 * owl)]);
        // a link that was down when the command got there holds the news (and the command): the countdown ends in "overdue"
        let held = stop_sent(sent, owl, None);
        assert_eq!(command_times(&held, sent + 1559.0, owl)[1], ahead("in 1s"));
        for after in [1560.0, 1561.0, 90_000.0] {
            assert_eq!(command_times(&held, sent + after, owl), [planned(sent + owl), ("overdue".to_string(), pal::AMBER)], "{} s after sending", after);
        }
        // the news that is on its way is no news yet: it counts only when the operator has it
        let on_its_way = stop_sent(sent, owl, Some(sent + 3.0 * owl));
        assert_eq!(command_times(&on_its_way, sent + 2.0 * owl, owl)[1], ("overdue".to_string(), pal::AMBER), "the link delayed it, and the operator can only see that it is late");
    }

    #[test]
    fn the_columns_of_the_command_table_leave_room_for_what_they_hold() {
        let w = |chars: usize| chars as i32 * SMALL.w as i32;
        // the longest countdown that can show: twice the light time of the farthest Mars, with a relay delay
        let widest = format!("in {}", fmt_duration(2.0 * 25.0 * 60.0)).chars().count().max("overdue".len());
        assert!(8 + w("999  ".len() + COMMAND_CHARS) <= COL_SENT, "the command text");
        assert!(COL_SENT + w("HH:MM:SS".len()) <= COL_AT_ROVER, "the time of sending");
        assert!(COL_AT_ROVER + w(widest.max("AT ROVER".len())) <= COL_BACK, "the arrival at the rover");
        assert!(COL_BACK + w(widest.max("BACK TO OP".len())) <= COL_STATE, "the news back at the operator");
        assert!(COL_STATE + w(STATE_CHARS.max("STATE (as known on Earth)".len())) <= CMD_BOX.w - 4, "the state");
    }
}

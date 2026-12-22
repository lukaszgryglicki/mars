//! Commands, system, objects and settings pages.

use crate::game::*;
use crate::gfx::*;
use crate::mappage::route_length;
use crate::pages::*;
use crate::prefs::{Prefs, QUALITY_NAMES, TV_NAMES};
use crate::sim::CmdState;
use crate::ui::*;
use crate::units::{fmt_duration, Quantity as Q};
use crate::util::*;

const PLAN_BOX: Rect = Rect::new(4, CONTENT_Y + 4, 392, 252);
const TIMES_BOX: Rect = Rect::new(400, CONTENT_Y + 4, 396, 252);
const CMD_BOX: Rect = Rect::new(4, CONTENT_Y + 262, 792, 252);
const CMD_ROWS: usize = 13;

fn state_text(s: &CmdState) -> String {
    match s {
        CmdState::Aborted(why) => format!("ABORTED: {}", why),
        s => s.label().to_string(),
    }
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
            let y = PLAN_BOX.y + 10 + i as i32 * 14;
            let (dist, brg) = dist_bearing(from.0, from.1, w.0, w.1);
            cum += dist;
            let r = Rect::new(PLAN_BOX.x + 2, y - 1, PLAN_BOX.w - 4, 14);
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
        let y = PLAN_BOX.y + 150;
        let (total, _) = route_length(pose.lon, pose.lat, &g.plan);
        let speed = g.speed_kmh / 3.6;
        txt(c, PLAN_BOX.x + 8, y, &format!("Route {}   drive time {}", d.prefs.units.fmt(Q::Length, total.max(cum)), fmt_duration(total / speed)), pal::TEXT);
        txt(c, PLAN_BOX.x + 8, y + 16, &format!("Speed limit for the command: {:.0} km/h (max {:.0})", g.speed_kmh, MAX_SPEED_KMH), pal::TEXT);
        bar(c, Rect::new(PLAN_BOX.x + 8, y + 32, 250, 10), (g.speed_kmh / MAX_SPEED_KMH) as f32, pal::CYAN);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 264, y + 28, 24, 18), "-", Act::Key(Key::Char('['), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 292, y + 28, 24, 18), "+", Act::Key(Key::Char(']'), Mods::NONE), false);
        let by = y + 50;
        d.ui.button(c, Rect::new(PLAN_BOX.x + 8, by, 118, 20), "SEND PLAN  Enter", Act::Key(Key::Enter, Mods::NONE), !g.plan.is_empty());
        d.ui.button(c, Rect::new(PLAN_BOX.x + 130, by, 80, 20), "UNDO  Bksp", Act::Key(Key::Backspace, Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 214, by, 80, 20), "CLEAR  Del", Act::Key(Key::Delete, Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 298, by, 86, 20), "ROVER STOP S", Act::Key(Key::Char('s'), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 8, by + 24, 186, 20), "SEND SPEED LIMIT  V", Act::Key(Key::Char('v'), Mods::NONE), false);
        d.ui.button(c, Rect::new(PLAN_BOX.x + 198, by + 24, 186, 20), "CANCEL SELECTED  X", Act::Key(Key::Char('x'), Mods::NONE), false);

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
        y += 6;
        for t in ["Commands travel at the speed of light and wait for a radio", "link: if the rover has none, they are held until it returns.", "You see what the rover did one light time later.", "STOP clears the rover's queue. SPEED sets its limit for later", "drives. CANCEL is itself a command: if the target already", "finished by the time it arrives, the cancel comes too late."] {
            txt(c, x, y, t, pal::DIM);
            y += 13;
        }
    }
    // the command table
    let c = &mut *d.c;
    panel(c, CMD_BOX, "COMMANDS SENT (newest first)");
    txt(c, CMD_BOX.x + 8, CMD_BOX.y + 8, "  #  COMMAND", pal::DIM);
    txt(c, CMD_BOX.x + 330, CMD_BOX.y + 8, "SENT", pal::DIM);
    txt(c, CMD_BOX.x + 396, CMD_BOX.y + 8, "AT ROVER", pal::DIM);
    txt(c, CMD_BOX.x + 470, CMD_BOX.y + 8, "STATE (as known on Earth)", pal::DIM);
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
        txt(c, CMD_BOX.x + 8, y, &format!("{:>3}  {}", cmd.id, ellipsize(&cmd.kind.label(), 44)), if k == g.cmd_sel { pal::WHITE } else { pal::TEXT });
        txt(c, CMD_BOX.x + 330, y, &utc(cmd.sent)[11..], pal::DIM);
        let at_rover = match cmd.received_at(earth) {
            Some(t) => utc(t)[11..].to_string(),
            None => format!("in {}", fmt_duration((cmd.arrive - earth).max(0.0))),
        };
        txt(c, CMD_BOX.x + 396, y, &at_rover, pal::DIM);
        let progress = if cmd.waypoints() > 0 { format!("  {}/{} wp", cmd.reached_at(earth), cmd.waypoints()) } else { String::new() };
        txt(c, CMD_BOX.x + 470, y, &ellipsize(&format!("{}{}", state_text(st), progress), 52), col);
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

pub fn commands_key(g: &mut Game, k: Key) -> bool {
    let n = g.sim.cmds.len().max(1);
    match k {
        Key::Up => g.cmd_sel = g.cmd_sel.saturating_sub(1),
        Key::Down => g.cmd_sel = (g.cmd_sel + 1).min(n - 1),
        Key::PageUp => g.cmd_sel = g.cmd_sel.saturating_sub(CMD_ROWS),
        Key::PageDown => g.cmd_sel = (g.cmd_sel + CMD_ROWS).min(n - 1),
        _ => return false,
    }
    true
}

/// Keys that act on commands on any page where the plan matters (camera, map, commands).
pub fn command_key(g: &mut Game, k: Key) -> bool {
    let result = match k {
        Key::Enter => g.send_plan().map(|id| format!("command #{} sent: it reaches the rover in {}", id, fmt_duration(g.sim.uplink_s()))),
        Key::Char('s') => g.send_stop().map(|id| format!("STOP #{} sent", id)),
        Key::Char('v') => g.send_speed().map(|id| format!("speed limit command #{} sent ({:.0} km/h)", id, g.speed_kmh)),
        Key::Char('x') => g.cancel_selected().map(|id| format!("cancel #{} sent: it arrives later than the command it cancels", id)),
        Key::Char('[') => {
            g.adjust_speed(-1.0);
            return true;
        }
        Key::Char(']') => {
            g.adjust_speed(1.0);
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
    let pose = g.sim.view_pose();
    // everything here is what the rover reported one light time ago, like the pose
    let (health, odometer) = (r.health, r.odometer);
    let (x, y) = g.sim.ground().to_xy(pose.lon, pose.lat);
    let mat = g.sim.ground().material(x, y);
    let queue = g.sim.cmds.iter().filter(|cmd| matches!(cmd.state_at(g.sim.earth_time()), CmdState::InFlight | CmdState::Received | CmdState::Executing)).count();
    let c = &mut *d.c;
    let u = &d.prefs.units;

    let power = Rect::new(4, CONTENT_Y + 4, 392, 168);
    panel(c, power, "POWER (RTG)");
    let x0 = power.x + 8;
    label_value(c, x0, power.y + 10, "RTG power level", &format!("{:.7} %", r.rtg_frac * 100.0), pal::GREEN, 150);
    label_value(c, x0, power.y + 24, "RTG electric output", &u.fmt(Q::Power, r.rtg_w), pal::TEXT, 150);
    label_value(c, x0, power.y + 38, "Power in use", &u.fmt(Q::Power, r.use_w), pal::TEXT, 150);
    bar(c, Rect::new(x0, power.y + 54, 370, 12), (r.use_w / r.rtg_w.max(1.0)) as f32, if r.use_w > r.rtg_w * 0.9 { pal::AMBER } else { pal::CYAN });
    txt(c, x0, power.y + 70, &format!("{:.0} % of the output is used", r.use_w / r.rtg_w.max(1.0) * 100.0), pal::DIM);
    label_value(c, x0, power.y + 88, "Rover health", &format!("{:.0} %", health), if health < 60.0 { pal::RED } else { pal::GREEN }, 150);
    bar(c, Rect::new(x0, power.y + 104, 370, 12), health / 100.0, if health < 60.0 { pal::RED } else { pal::GREEN });
    label_value(c, x0, power.y + 124, "Odometer", &u.fmt(Q::Length, odometer), pal::TEXT, 150);
    label_value(c, x0, power.y + 138, "Under the wheels", crate::rover::surface_label(mat), pal::TEXT, 150);
    label_value(c, x0, power.y + 152, "Power to spare", &u.fmt(Q::Power, (r.rtg_w - r.use_w).max(0.0)), pal::TEXT, 150);

    let link = Rect::new(400, CONTENT_Y + 4, 396, 168);
    panel(c, link, "RADIO LINK");
    let l = &r.link;
    let x1 = link.x + 8;
    label_value(c, x1, link.y + 10, "Path", match l.kind { crate::comms::LinkKind::Direct => "direct to Earth", crate::comms::LinkKind::Relay => "via the orbiter", crate::comms::LinkKind::None => "NONE" }, link_colour(l.kind), 170);
    label_value(c, x1, link.y + 24, "Quality", &format!("{:.0} %   {:.0} kbit/s", l.quality * 100.0, l.rate_kbps), pal::TEXT, 170);
    bar(c, Rect::new(x1, link.y + 40, 370, 10), l.quality, if l.quality < 0.35 { pal::AMBER } else { pal::GREEN });
    label_value(c, x1, link.y + 56, "Earth in the sky", &format!("azimuth {:.0}\u{b0}  elevation {:+.1}\u{b0}", l.earth_az_deg, l.earth_el_deg), pal::TEXT, 170);
    label_value(c, x1, link.y + 70, "Terrain horizon that way", &format!("{:+.1}\u{b0}", l.terrain_mask_deg), pal::TEXT, 170);
    label_value(c, x1, link.y + 84, "Orbiter elevation", &format!("{:+.1}\u{b0}  sees Earth: {}", l.relay_el_deg, if l.relay_sees_earth { "yes" } else { "no" }), pal::TEXT, 170);
    label_value(c, x1, link.y + 98, "Sun-Earth-Mars angle", &format!("{:.1}\u{b0}", l.sep_deg), if l.sep_deg < 8.0 { pal::AMBER } else { pal::TEXT }, 170);
    label_value(c, x1, link.y + 112, "Light time one way", &fmt_duration(l.owlt_s), pal::CYAN, 170);
    if !l.reason.is_empty() {
        txt(c, x1, link.y + 126, &ellipsize(l.reason, 62), pal::RED);
    }
    // what is coming (a flat horizon is assumed)
    txt(c, x1, link.y + 140, "Next link changes at the rover (flat horizon):", pal::DIM);
    let shown: Vec<String> = forecast.iter().take(3).map(|(t, up)| format!("{} {}", &utc(*t)[5..16], if *up { "UP" } else { "DOWN" })).collect();
    txt(c, x1, link.y + 153, &ellipsize(&if shown.is_empty() { "none in the next 36 hours".to_string() } else { shown.join("  ") }, 62), pal::TEXT);

    let rv = Rect::new(4, CONTENT_Y + 178, 392, 160);
    panel(c, rv, "ROVER");
    let x2 = rv.x + 8;
    label_value(c, x2, rv.y + 10, "Speed", &u.fmt(Q::RoverSpeed, pose.speed as f64), pal::TEXT, 150);
    label_value(c, x2, rv.y + 24, "Heading", &format!("{:03.0}\u{b0} {}", pose.heading, compass_point(pose.heading as f64)), pal::TEXT, 150);
    label_value(c, x2, rv.y + 38, "Position", &format!("{} {}", u.coord(pose.lat, true), u.coord(pose.lon, false)), pal::TEXT, 150);
    label_value(c, x2, rv.y + 52, "Altitude", &u.fmt(Q::Length, pose.alt as f64), pal::TEXT, 150);
    label_value(c, x2, rv.y + 66, "Slope under it", &u.fmt(Q::Slope, r.slope_deg as f64), pal::TEXT, 150);
    label_value(c, x2, rv.y + 80, "Commands in the pipeline", &format!("{}", queue), pal::TEXT, 150);
    label_value(c, x2, rv.y + 94, "Speed limit set", &format!("{:.0} km/h", g.speed_kmh), pal::DIM, 150);
    label_value(c, x2, rv.y + 108, "Camera", &format!("{}  fov {:.0}\u{b0}", g.cam.mode.label(), g.cam.fov), pal::DIM, 150);
    label_value(c, x2, rv.y + 122, "Picture", &format!("{} ms per frame", g.render_ms as i32), pal::DIM, 150);
    label_value(c, x2, rv.y + 136, "Terrain", if g.rebuilding() { "re-centring..." } else { "ready" }, pal::DIM, 150);

    let game = Rect::new(400, CONTENT_Y + 178, 396, 160);
    panel(c, game, "THIS GAME");
    let x3 = game.x + 8;
    label_value(c, x3, game.y + 10, "Randomness", &g.sim.chaos.describe(), pal::TEXT, 134);
    label_value(c, x3, game.y + 24, "Game started (Earth)", &utc(g.sim.start_e), pal::TEXT, 134);
    label_value(c, x3, game.y + 38, "Earth time now", &utc(g.sim.earth_time()), pal::TEXT, 134);
    label_value(c, x3, game.y + 52, "Telemetry samples", &format!("{} (every 10 s)", g.sim.history.len()), pal::DIM, 134);
    label_value(c, x3, game.y + 66, "Path points", &format!("{}", g.sim.track.len()), pal::DIM, 134);
    label_value(c, x3, game.y + 80, "Real time elapsed", &fmt_duration(g.real_t), pal::DIM, 134);
    txt(c, x3, game.y + 100, "Time runs 1 s per second. Esc: menu, save, load.", pal::DIM);
    txt(c, x3, game.y + 114, "P pauses (this console only: the planet does not care).", pal::DIM);

    let dl = Rect::new(4, CONTENT_Y + 344, 792, 170);
    panel(c, dl, "5 m CTX IMAGERY AND OTHER MAP DATA");
    let here = crate::ctx::TileId::containing(pose.lon, pose.lat);
    let ready = here.is_some_and(|t| g.assets.geo.ctx.is_ready(t));
    txt(c, dl.x + 8, dl.y + 10, &format!("Tile under the rover: {}  {}", here.map_or("-".to_string(), |t| t.name()), if ready { "5 m imagery available" } else { "not downloaded: using the Viking colour map and procedural detail" }), if ready { pal::GREEN } else { pal::AMBER });
    for (i, (t, text)) in downloads.iter().enumerate().take(5) {
        txt(c, dl.x + 8, dl.y + 28 + i as i32 * 14, &format!("{}  {}", t.name(), text), pal::CYAN);
    }
    if downloads.is_empty() {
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
        txt_r(c, boxr.right() - 10, y, &format!("{:03.0}\u{b0} {}", p.bearing, compass_point(p.bearing)), pal::TEXT);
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
                g.cam.az = p.bearing;
                g.cam.el = 0.0;
                g.dirty = true;
                g.page = Page::Camera;
            }
        }
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------------------------------------
// settings

pub const SETTING_ROWS: usize = 7 + 14;

pub fn setting_text(prefs: &Prefs, row: usize) -> (String, String) {
    match row {
        0 => ("Unit system".to_string(), prefs.units.system().name().to_string()),
        1 => ("Coordinates".to_string(), prefs.units.coord_style().name().to_string()),
        2 => ("Old-TV picture effect".to_string(), TV_NAMES[prefs.tv as usize % 4].to_string()),
        3 => ("Scan lines".to_string(), if prefs.scanlines { "on" } else { "off" }.to_string()),
        4 => ("Camera picture size".to_string(), QUALITY_NAMES[prefs.quality as usize % 4].to_string()),
        5 => ("Sound volume".to_string(), format!("{:.0} %", prefs.volume * 100.0)),
        6 => ("Sound".to_string(), if prefs.muted { "muted" } else { "on" }.to_string()),
        n => {
            let q = Q::ALL[n - 7];
            (format!("Unit of: {}", q.name()), prefs.units.label(q).to_string())
        }
    }
}

pub fn settings(d: &mut Draw, g: &mut Game) {
    d.c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let c = &mut *d.c;
    let boxr = Rect::new(4, CONTENT_Y + 4, 480, 508);
    panel(c, boxr, "SETTINGS");
    for row in 0..SETTING_ROWS {
        let y = boxr.y + 12 + row as i32 * 20 + if row >= 7 { 10 } else { 0 };
        let r = Rect::new(boxr.x + 4, y - 3, boxr.w - 8, 19);
        if row == g.set_sel {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL2);
        }
        d.ui.add(r, Act::Row(LIST_SET, row));
        let (name, value) = setting_text(d.prefs, row);
        txt(c, boxr.x + 12, y, &name, if row == g.set_sel { pal::WHITE } else { pal::DIM });
        txt(c, boxr.x + 250, y, &format!("< {} >", value), if row == g.set_sel { pal::AMBER } else { pal::TEXT });
    }
    let help = Rect::new(490, CONTENT_Y + 4, 306, 508);
    panel(c, help, "HELP");
    let mut y = help.y + 12;
    for line in [
        "Up/Down: choose a setting",
        "Left/Right or click: change it",
        "",
        "Units default to metric with the",
        "best fitting prefix (5e-8 Sv/h is",
        "shown as 50 nSv/h). Switching the",
        "system resets the single units.",
        "",
        "The picture effect follows the radio",
        "link: a poor link gives snow, torn",
        "lines and dropouts.",
        "",
        "Camera picture size 'auto' follows",
        "the frame rate of this computer.",
        "",
        "Randomness of this game:",
    ] {
        txt(c, help.x + 10, y, line, pal::DIM);
        y += 14;
    }
    txt(c, help.x + 10, y, &g.sim.chaos.describe(), pal::TEXT);
    y += 14;
    txt(c, help.x + 10, y, "(chosen on the start screen)", pal::DIM);
}

/// Changes a setting: `dir` is +1/-1 (or 0 to toggle/advance).
pub fn change_setting(prefs: &mut Prefs, row: usize, dir: i32) {
    let step = |v: u8, n: u8| -> u8 { ((v as i32 + if dir == 0 { 1 } else { dir }).rem_euclid(n as i32)) as u8 };
    match row {
        0 => prefs.units.cycle_system(),
        1 => prefs.units.cycle_coord_style(),
        2 => prefs.tv = step(prefs.tv, 4),
        3 => prefs.scanlines = !prefs.scanlines,
        4 => prefs.quality = step(prefs.quality, 4),
        5 => prefs.volume = (prefs.volume + 0.05 * if dir == 0 { 1.0 } else { dir as f32 }).clamp(0.0, 1.0),
        6 => prefs.muted = !prefs.muted,
        n => {
            if let Some(q) = Q::ALL.get(n - 7) {
                prefs.units.cycle(*q);
            }
        }
    }
}

pub fn settings_key(g: &mut Game, prefs: &mut Prefs, k: Key) -> bool {
    match k {
        Key::Up => g.set_sel = (g.set_sel + SETTING_ROWS - 1) % SETTING_ROWS,
        Key::Down => g.set_sel = (g.set_sel + 1) % SETTING_ROWS,
        Key::Left => change_setting(prefs, g.set_sel, -1),
        Key::Right | Key::Enter | Key::Space => change_setting(prefs, g.set_sel, 1),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_change_and_wrap() {
        let mut p = Prefs::default();
        let before = p.tv;
        change_setting(&mut p, 2, 1);
        assert_eq!(p.tv, (before + 1) % 4);
        change_setting(&mut p, 2, -1);
        assert_eq!(p.tv, before);
        p.tv = 0;
        change_setting(&mut p, 2, -1);
        assert_eq!(p.tv, 3);
        change_setting(&mut p, 3, 0);
        assert!(!p.scanlines);
        for _ in 0..40 {
            change_setting(&mut p, 5, 1);
        }
        assert_eq!(p.volume, 1.0);
        for _ in 0..40 {
            change_setting(&mut p, 5, -1);
        }
        assert_eq!(p.volume, 0.0);
        change_setting(&mut p, 6, 0);
        assert!(p.muted);
        let before = p.units.label(Q::Pressure);
        change_setting(&mut p, 7 + Q::ALL.iter().position(|q| *q == Q::Pressure).unwrap(), 1);
        assert_ne!(p.units.label(Q::Pressure), before);
        for row in 0..SETTING_ROWS {
            let (name, value) = setting_text(&p, row);
            assert!(!name.is_empty() && !value.is_empty(), "row {}", row);
        }
    }

    #[test]
    fn command_states_read_naturally() {
        assert_eq!(state_text(&CmdState::Executing), "EXECUTING");
        assert_eq!(state_text(&CmdState::Aborted("SLIPPING".into())), "ABORTED: SLIPPING");
    }
}

//! Charts page: a line chart of every telemetry channel against time, scrollable and zoomable, in the operator's units.

use crate::game::*;
use crate::gfx::*;
use crate::pages::*;
use crate::telemetry::{CHANNELS, NCH};
use crate::ui::*;
use crate::units::{fmt_duration, AxisUnit};

const LIST: Rect = Rect::new(4, CONTENT_Y + 4, 176, 510);
pub const PLOT: Rect = Rect::new(250, CONTENT_Y + 38, 540, 340);

pub fn window_label(i: usize) -> &'static str {
    ["5 MIN", "15 MIN", "1 HOUR", "3 HOURS", "6 HOURS", "24 HOURS", "ALL"][i.min(6)]
}

/// A "nice" step (1, 2 or 5 times a power of ten) that is at least `raw`.
pub fn nice_step(raw: f64) -> f64 {
    if !(raw.is_finite() && raw > 0.0) {
        return 1.0;
    }
    let p = 10f64.powf(raw.log10().floor());
    let m = raw / p;
    p * if m <= 1.0 {
        1.0
    } else if m <= 2.0 {
        2.0
    } else if m <= 5.0 {
        5.0
    } else {
        10.0
    }
}

/// The "latest" readout: the last value with its unit, or "flat" at the flat end of a 1:n axis.
fn latest_text(axis: Option<&AxisUnit>, v: f64, decimals: usize, unit: &str) -> String {
    if axis.is_some_and(|a| a.is_flat(v)) {
        return "flat".to_string();
    }
    format!("{} {}", fmt_tick(v, 10f64.powi(-(decimals as i32))), unit)
}

pub fn fmt_tick(v: f64, step: f64) -> String {
    let dec = (-step.log10().floor()).clamp(0.0, 8.0) as usize;
    let v = if v.abs() < step * 1e-6 { 0.0 } else { v };
    format!("{:.*}", dec, v)
}

/// The time span shown: (start, end) in seconds, and the span of all samples.
pub fn visible_span(g: &Game) -> Option<(f64, f64, f64, f64)> {
    let h = g.sim.history_visible();
    let (first, last) = (h.first()?.t, h.last()?.t);
    let w = CHART_WINDOWS_S[g.chart.window.min(CHART_WINDOWS_S.len() - 1)];
    let w = if w <= 0.0 { (last - first).max(10.0) } else { w };
    let back = g.chart.back_s.clamp(0.0, (last - first - w).max(0.0));
    let end = last - back;
    Some((end - w, end, first, last))
}

/// (time, SI value) pairs of a channel inside a time span.
pub fn samples(g: &Game, ch: usize, t0: f64, t1: f64) -> Vec<(f64, f64)> {
    let h = g.sim.history_visible();
    let a = h.partition_point(|s| s.t < t0);
    let b = h.partition_point(|s| s.t <= t1);
    h[a..b].iter().map(|s| (s.t, s.v[ch] as f64)).collect()
}

pub fn charts(d: &mut Draw, g: &mut Game) {
    let c = &mut *d.c;
    c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    panel(c, LIST, "CHANNELS");
    for (i, channel) in CHANNELS.iter().enumerate().take(NCH) {
        let y = LIST.y + 8 + i as i32 * 14;
        let r = Rect::new(LIST.x + 2, y - 1, LIST.w - 4, 14);
        if i == g.chart.sel {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL2);
        }
        d.ui.add(r, Act::Row(LIST_CHART, i));
        txt(c, LIST.x + 8, y, channel.name, if i == g.chart.sel { pal::AMBER } else { pal::TEXT });
    }
    let sel = g.chart.sel.min(NCH - 1);
    let def = &CHANNELS[sel];
    if let Some(newest) = g.sim.history_visible().last().map(|s| s.t) {
        // a scrolled-back window stays on the same moments while new samples arrive
        if g.chart.back_s > 0.0 && g.chart.last_seen > 0.0 && newest > g.chart.last_seen {
            g.chart.back_s += newest - g.chart.last_seen;
        }
        g.chart.last_seen = newest;
    }
    let Some((t0, t1, first, last)) = visible_span(g) else {
        txt(c, LIST.right() + 16, CONTENT_Y + 20, "no samples yet", pal::DIM);
        return;
    };
    g.chart.back_s = (last - t1).max(0.0);
    let pts: Vec<(f64, f64)> = samples(g, sel, t0, t1).into_iter().filter(|p| p.1.is_finite()).collect();
    let max_abs = pts.iter().fold(0.0f64, |m, p| m.max(p.1.abs()));
    let axis = def.q.map(|q| d.prefs.units.axis(q, max_abs));
    let conv = |v: f64| axis.as_ref().map_or(v, |a| a.apply(v));
    let unit = axis.as_ref().map_or(def.unit.to_string(), |a| a.symbol.clone());
    let vals: Vec<(f64, f64)> = pts.iter().map(|p| (p.0, conv(p.1))).filter(|p| p.1.is_finite()).collect();

    big(c, LIST.right() + 14, CONTENT_Y + 6, def.name, pal::AMBER, 1, Align::Left);
    let now_text = vals.last().map_or("-".to_string(), |p| latest_text(axis.as_ref(), p.1, def.decimals, &unit));
    txt_r(c, W as i32 - 8, CONTENT_Y + 10, &format!("latest {}", now_text), pal::TEXT);

    let (mut lo, mut hi) = vals.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    if vals.is_empty() {
        (lo, hi) = (0.0, 1.0);
    }
    let (data_lo, data_hi) = (lo, hi);
    if hi - lo < 1e-12 * lo.abs().max(1.0) || (hi - lo).abs() < 1e-9 {
        let pad = (lo.abs() * 0.02).max(0.5);
        lo -= pad;
        hi += pad;
    }
    let pad = (hi - lo) * 0.08;
    let (lo_p, hi_p) = (lo - pad, hi + pad);
    let step = nice_step((hi_p - lo_p) / 6.0);
    let (ylo, yhi) = ((lo_p / step).floor() * step, (hi_p / step).ceil() * step);

    panel(c, PLOT, "");
    let (px, py, pw, ph) = (PLOT.x, PLOT.y, PLOT.w, PLOT.h);
    let ymap = |v: f64| py + ph - 1 - (((v - ylo) / (yhi - ylo)) * (ph - 2) as f64).round() as i32;
    let xmap = |t: f64| px + (((t - t0) / (t1 - t0)) * (pw - 1) as f64).round() as i32;
    // grid and labels
    let ticks = (((yhi - ylo) / step).round() as i64).clamp(0, 64);
    for i in 0..=ticks {
        let v = ylo + i as f64 * step;
        let y = ymap(v);
        c.hline(px + 1, y, pw - 2, pal::PANEL2);
        txt_r(c, px - 4, y - 6, &fmt_tick(v, step), pal::DIM);
    }
    let span = t1 - t0;
    const TSTEPS: [f64; 19] = [10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0, 10_800.0, 21_600.0, 43_200.0, 86_400.0, 172_800.0, 604_800.0, 1_209_600.0, 2_592_000.0, 7_776_000.0];
    let tstep = TSTEPS.iter().copied().find(|s| span / s <= 7.0).unwrap_or(7_776_000.0);
    let first_tick = (t0 / tstep).ceil();
    for k in 0..64 {
        let t = (first_tick + k as f64) * tstep;
        if t > t1 {
            break;
        }
        let x = xmap(t);
        c.vline(x, py + 1, ph - 2, pal::PANEL2);
        let text = utc(t);
        let label = if tstep >= 86_400.0 {
            text[5..10].to_string()
        } else if tstep < 60.0 {
            text[11..19].to_string()
        } else {
            text[11..16].to_string()
        };
        c.text_aligned(x, py + ph + 3, &label, pal::DIM, &SMALL, 1, Align::Center);
    }
    // the curve: one min-max bar per pixel column, joined by a line through the means
    c.set_clip(px + 1, py + 1, pw - 2, ph - 2);
    let col_of = |t: f64| (((t - t0) / span) * (pw - 1) as f64).round() as i32;
    if vals.len() >= 2 && vals.len() as i32 <= pw / 2 {
        let line: Vec<(i32, i32)> = vals.iter().map(|p| (xmap(p.0), ymap(p.1))).collect();
        c.polyline(&line, pal::GREEN);
        for p in &line {
            c.fill_rect(p.0 - 1, p.1 - 1, 3, 3, pal::GREEN);
        }
    } else {
        let mut cols: Vec<Option<(f64, f64, f64, u32)>> = vec![None; pw as usize];
        for p in &vals {
            let i = col_of(p.0).clamp(0, pw - 1) as usize;
            cols[i] = Some(match cols[i] {
                None => (p.1, p.1, p.1, 1),
                Some((a, b, s, n)) => (a.min(p.1), b.max(p.1), s + p.1, n + 1),
            });
        }
        let mut prev: Option<(i32, i32)> = None;
        for (i, col) in cols.iter().enumerate() {
            if let Some((a, b, s, n)) = col {
                let x = px + i as i32;
                c.vline(x, ymap(*b), (ymap(*a) - ymap(*b)).max(0) + 1, pal::GREEN);
                let m = ymap(s / *n as f64);
                if let Some(q) = prev {
                    c.line(q.0, q.1, x, m, pal::GREEN);
                }
                prev = Some((x, m));
            }
        }
    }
    c.reset_clip();
    // cursor
    let (mx, my) = d.ui.mouse;
    if PLOT.contains(mx, my) && !vals.is_empty() {
        let tt = t0 + (mx - px) as f64 / (pw - 1) as f64 * span;
        let i = vals.partition_point(|p| p.0 < tt).min(vals.len() - 1);
        let j = if i > 0 && (tt - vals[i - 1].0).abs() < (vals[i].0 - tt).abs() { i - 1 } else { i };
        let (ts, vs) = vals[j];
        let x = xmap(ts);
        c.vline(x, py + 1, ph - 2, pal::AMBER);
        c.disc(x, ymap(vs), 3, pal::AMBER);
        let label = format!("{}  {} {}", utc(ts), fmt_tick(vs, step / 20.0), unit);
        let w = SMALL.width_of(&label, 1) as i32 + 8;
        let lx = if x + w + 6 > px + pw { x - w - 4 } else { x + 6 };
        c.fill_rect(lx, py + 4, w, 16, pal::PANEL2);
        c.frame(lx, py + 4, w, 16, pal::AMBER);
        txt(c, lx + 4, py + 7, &label, pal::AMBER);
    }
    d.ui.add(PLOT, Act::Area(AREA_CHART));

    // window and scroll buttons
    let y = PLOT.bottom() + 22;
    for i in 0..CHART_WINDOWS_S.len() {
        d.ui.button(c, Rect::new(LIST.right() + 14 + i as i32 * 62, y, 60, 18), window_label(i), Act::Key(Key::Char(char::from(b'1' + i as u8)), Mods::NONE), g.chart.window == i);
    }
    let bx = LIST.right() + 14;
    for (i, (label, key, m)) in [("<<", Key::Left, Mods::SHIFT), ("<", Key::Left, Mods::NONE), (">", Key::Right, Mods::NONE), (">>", Key::Right, Mods::SHIFT), ("NOW", Key::End, Mods::NONE)].iter().enumerate() {
        d.ui.button(c, Rect::new(bx + i as i32 * 44, y + 24, 40, 18), label, Act::Key(*key, *m), false);
    }
    // statistics
    if !vals.is_empty() {
        let n = vals.len() as f64;
        let mean = vals.iter().map(|p| p.1).sum::<f64>() / n;
        let st = format!("min {}  max {}  mean {} {}   {} samples, one every 10 s", fmt_tick(data_lo, step / 20.0), fmt_tick(data_hi, step / 20.0), fmt_tick(mean, step / 20.0), unit, vals.len());
        txt(c, LIST.right() + 14, y + 50, &st, pal::TEXT);
    }
    let back = (last - t1).max(0.0);
    txt(c, LIST.right() + 14, y + 64, &format!("{} - {}   back {}   history {}", utc(t0), utc(t1), if back < 1.0 { "0 (live)".to_string() } else { fmt_duration(back) }, fmt_duration(last - first)), pal::DIM);
    txt(c, LIST.right() + 14, y + 78, "Up/Down: channel   1-7: window   Left/Right: scroll (Shift: faster)   End: live   U: unit", pal::DIM);
}

pub fn charts_key(g: &mut Game, prefs: &mut crate::prefs::Prefs, k: Key, m: Mods) -> bool {
    let span = visible_span(g).map_or(300.0, |s| s.1 - s.0);
    match k {
        Key::Up => g.chart.sel = (g.chart.sel + NCH - 1) % NCH,
        Key::Down => g.chart.sel = (g.chart.sel + 1) % NCH,
        Key::PageUp => g.chart.sel = (g.chart.sel + NCH - 8) % NCH,
        Key::PageDown => g.chart.sel = (g.chart.sel + 8) % NCH,
        Key::Char(c @ '1'..='7') => {
            g.chart.window = c as usize - '1' as usize;
            g.chart.back_s = 0.0;
        }
        Key::Left => g.chart.back_s += span * if m.shift { 0.9 } else { 0.25 },
        Key::Right => g.chart.back_s = (g.chart.back_s - span * if m.shift { 0.9 } else { 0.25 }).max(0.0),
        Key::End => g.chart.back_s = 0.0,
        Key::Home => g.chart.back_s = f64::MAX / 4.0,
        Key::Char('u') => {
            if let Some(q) = CHANNELS[g.chart.sel].q {
                prefs.units.cycle(q);
            }
        }
        Key::Char('+') | Key::Char('=') => g.chart.window = g.chart.window.saturating_sub(1),
        Key::Char('-') | Key::Char('_') => g.chart.window = (g.chart.window + 1).min(CHART_WINDOWS_S.len() - 1),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_steps_are_round_numbers() {
        assert_eq!(nice_step(0.7), 1.0);
        assert_eq!(nice_step(1.3), 2.0);
        assert_eq!(nice_step(3.0), 5.0);
        assert_eq!(nice_step(7.0), 10.0);
        assert!((nice_step(0.034) - 0.05).abs() < 1e-12);
        assert_eq!(nice_step(0.0), 1.0);
        assert_eq!(nice_step(f64::NAN), 1.0);
        assert_eq!(fmt_tick(12.0, 5.0), "12");
        assert_eq!(fmt_tick(0.25, 0.05), "0.25");
        assert_eq!(fmt_tick(-1e-12, 0.5), "0.0");
    }

    #[test]
    fn the_latest_readout_of_a_flat_slope_says_flat() {
        use crate::units::{Quantity, Units};
        let mut m = Units::new();
        m.cycle(Quantity::Slope);
        m.cycle(Quantity::Slope);
        let ax = m.axis(Quantity::Slope, 12.0);
        assert_eq!(latest_text(Some(&ax), ax.apply(0.0), 1, ""), "flat");
        assert_eq!(latest_text(Some(&ax), ax.apply(10.0), 1, ""), "5.7 ");
        assert_eq!(latest_text(None, 2.5, 1, "m"), "2.5 m");
    }

    #[test]
    fn window_names_cover_every_window() {
        assert_eq!(CHART_WINDOWS_S.len(), 7);
        assert_eq!(window_label(0), "5 MIN");
        assert_eq!(window_label(6), "ALL");
    }
}

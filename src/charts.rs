//! Charts page: a line chart of every telemetry channel against time, scrollable and zoomable, in the operator's units.
//! A chart can have a logarithmic scale when its readings are never negative (the light level climbs over eight decades).

use crate::game::*;
use crate::gfx::*;
use crate::pages::*;
use crate::prefs::Prefs;
use crate::telemetry::{ch, CHANNELS, NCH};
use crate::ui::*;
use crate::units::{fmt_duration, AxisUnit, Quantity, Units};

const LIST: Rect = Rect::new(4, CONTENT_Y + 4, 176, 510);
pub const PLOT: Rect = Rect::new(250, CONTENT_Y + 38, 540, 340);

pub fn window_label(i: usize) -> &'static str {
    ["5 MIN", "15 MIN", "1 HOUR", "3 HOURS", "6 HOURS", "24 HOURS", "ALL"][i.min(6)]
}

/// Whether a channel can have a log scale: its readings are never negative. Temperatures, the altitude, coordinates and
/// angles (a wind direction or the heading of a camera goes round, a pitch, a roll or a tilt leans both ways) cannot, and
/// neither can the LV, a logarithm already.
pub fn log_scale_ok(channel: usize) -> bool {
    channel < NCH && !matches!(channel, ch::AIR_TEMP | ch::GROUND_TEMP | ch::WIND_DIR | ch::LV | ch::ALTITUDE | ch::LON | ch::LAT | ch::PITCH | ch::ROLL | ch::SUN_ELEV | ch::CAM_AZ | ch::CAM_EL)
}

/// Whether the chart of a channel is drawn with a log scale.
pub fn log_on(prefs: &Prefs, channel: usize) -> bool {
    log_scale_ok(channel) && (prefs.chart_log >> channel) & 1 == 1
}

/// The vertical axis of a chart: linear, or logarithmic.
#[derive(Clone, Debug)]
pub struct YAxis {
    /// The ends: values on a linear axis, their base 10 logarithms on a log axis.
    lo: f64,
    hi: f64,
    log: bool,
    /// The distance between the grid lines of a linear axis.
    step: f64,
    /// A log axis of readings some of which are zero, which has no logarithm: they are drawn on its bottom line.
    zero_line: bool,
}

impl YAxis {
    /// The axis of the readings between `lo` and `hi`, with room around them and round numbers at the ends.
    pub fn linear(lo: f64, hi: f64) -> YAxis {
        let (mut lo, mut hi) = (lo, hi);
        if hi - lo < 1e-12 * lo.abs().max(1.0) || (hi - lo).abs() < 1e-9 {
            let pad = (lo.abs() * 0.02).max(0.5);
            lo -= pad;
            hi += pad;
        }
        let pad = (hi - lo) * 0.08;
        let (lo_p, hi_p) = (lo - pad, hi + pad);
        let step = nice_step((hi_p - lo_p) / 6.0);
        YAxis { lo: (lo_p / step).floor() * step, hi: (hi_p / step).ceil() * step, log: false, step, zero_line: false }
    }

    /// A log axis for the readings, or `None` when none of them is positive.
    pub fn log(values: &[f64]) -> Option<YAxis> {
        let (min, max) = values.iter().copied().filter(|v| *v > 0.0).fold((f64::MAX, 0.0f64), |(a, b), v| (a.min(v), b.max(v)));
        YAxis::log_of(min, max, values.iter().any(|v| *v <= 0.0))
    }

    /// A log axis for readings whose smallest and largest positive values are `min` and `max` (`max` 0 when none is
    /// positive: then `None`), some of which are zero or less when `zero_line`.
    pub fn log_of(min: f64, max: f64, zero_line: bool) -> Option<YAxis> {
        if max <= 0.0 {
            return None;
        }
        let (mut lo, mut hi) = (min.log10(), max.log10());
        if hi - lo < 0.3 {
            let mid = (lo + hi) / 2.0;
            (lo, hi) = (mid - 0.15, mid + 0.15);
        }
        let pad = (hi - lo) * 0.08;
        (lo, hi) = (lo - pad, hi + pad);
        if zero_line {
            lo -= (hi - lo) * 0.12;
        }
        Some(YAxis { lo, hi, log: true, step: 0.0, zero_line })
    }

    pub fn is_log(&self) -> bool {
        self.log
    }

    pub fn has_zero_line(&self) -> bool {
        self.zero_line
    }

    /// Decimals of the grid labels of a linear axis (none for a log axis): a reading shown beside it needs at least these.
    pub fn label_decimals(&self) -> usize {
        if self.log {
            0
        } else {
            (-self.step.log10().floor()).clamp(0.0, 8.0) as usize
        }
    }

    /// Where a reading is on the axis: 0 at the bottom, 1 at the top. A reading that is not positive is at the bottom of a log axis.
    pub fn frac(&self, v: f64) -> f64 {
        if !self.log {
            (v - self.lo) / (self.hi - self.lo)
        } else if v > 0.0 {
            ((v.log10() - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The grid lines, from the bottom up, with their labels. A log axis has a line at every power of ten, with the 2 and 5
    /// (or every digit) between them when it spans only a few decades, and at every few powers when it spans very many.
    pub fn ticks(&self) -> Vec<(f64, String)> {
        if !self.log {
            let n = (((self.hi - self.lo) / self.step).round() as i64).clamp(0, 64);
            return (0..=n)
                .map(|i| {
                    let v = self.lo + i as f64 * self.step;
                    (v, fmt_tick(v, self.step))
                })
                .collect();
        }
        let mut out = Vec::new();
        let span = self.hi - self.lo;
        if self.zero_line {
            out.push((0.0, "0".to_string()));
        }
        let (digits, stride): (&[u32], i32) = if span < 1.5 {
            (&[1, 2, 3, 4, 5, 6, 7, 8, 9], 1)
        } else if span < 3.5 {
            (&[1, 2, 5], 1)
        } else {
            (&[1], (span / 12.0).ceil() as i32)
        };
        // a line this close to the "0" line would hide its label
        let bottom = if self.zero_line { self.lo + span * 0.05 } else { self.lo - 1e-9 };
        let first = self.lo.floor() as i32;
        let mut e = first - first.rem_euclid(stride);
        while e as f64 <= self.hi {
            for &m in digits {
                let v = m as f64 * 10f64.powi(e);
                let l = v.log10();
                if l >= bottom && l <= self.hi + 1e-9 {
                    out.push((v, fmt_log_tick(m, e)));
                }
            }
            e += stride;
        }
        out
    }

    /// A reading as the cursor and the statistics show it.
    pub fn fmt(&self, v: f64) -> String {
        if self.log {
            fmt_log_value(v)
        } else {
            fmt_tick(v, self.step / 20.0)
        }
    }
}

/// The label of a grid line of a log axis, `digit` times ten to the power `exp`: 5000, 0.2, 0.0003, or 3e-7 beyond that.
fn fmt_log_tick(digit: u32, exp: i32) -> String {
    match exp {
        0..=6 => format!("{}{}", digit, "0".repeat(exp as usize)),
        -4..=-1 => format!("{:.*}", (-exp) as usize, digit as f64 * 10f64.powi(exp)),
        _ => format!("{}e{}", digit, exp),
    }
}

/// A reading of a log chart with three significant digits (four from 1000 up), or in the exponent form when it is very small or large.
fn fmt_log_value(v: f64) -> String {
    let a = v.abs();
    if a == 0.0 || !v.is_finite() {
        return "0".to_string();
    }
    if !(1e-4..1e7).contains(&a) {
        return format!("{:.2e}", v);
    }
    format!("{:.*}", (2 - a.log10().floor() as i32).clamp(0, 8) as usize, v)
}

/// The unit of a log axis: the prefix of the largest reading, as on a linear chart, or a smaller one (down to none)
/// when the smallest reading would be below 0.0001 in it: the light level reads 0.0003 lx at night, and not 3e-7 klx.
fn log_axis_unit(units: &Units, q: Quantity, max_si: f64, min_si: f64) -> AxisUnit {
    let mut axis = units.axis(q, max_si);
    let mut probe = max_si;
    for _ in 0..4 {
        if axis.apply(min_si) >= 1e-4 {
            break;
        }
        probe /= 1000.0;
        let smaller = units.axis(q, probe);
        if smaller.symbol == axis.symbol {
            break;
        }
        axis = smaller;
    }
    axis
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

/// Decimals of the "latest" readout: the channel's own, or more when the grid labels beside it have more.
fn latest_decimals(decimals: usize, yax: &YAxis) -> usize {
    decimals.max(yax.label_decimals())
}

pub fn fmt_tick(v: f64, step: f64) -> String {
    let dec = (-step.log10().floor()).clamp(0.0, 8.0) as usize;
    let v = if v.abs() < step * 1e-6 { 0.0 } else { v };
    format!("{:.*}", dec, v)
}

/// The time span shown: (start, end) in seconds, and the span of all samples.
pub fn visible_span(g: &Game) -> Option<(f64, f64, f64, f64)> {
    let h = g.history();
    let (first, last) = (h.first()?.t, h.last()?.t);
    let w = g.chart.window_s(last - first);
    let back = g.chart.back_s.clamp(0.0, (last - first - w).max(0.0));
    let end = last - back;
    Some((end - w, end, first, last))
}

/// The length of the whole history of the readings Earth has, seconds (0 before the first reading).
pub fn history_s(g: &Game) -> f64 {
    let h = g.history();
    match (h.first(), h.last()) {
        (Some(a), Some(b)) => b.t - a.t,
        _ => 0.0,
    }
}

/// The samples inside a time span, where they are.
fn window_of<T>(h: &[crate::sim::Stamped<T>], t0: f64, t1: f64) -> &[crate::sim::Stamped<T>] {
    let a = h.partition_point(|s| s.t < t0);
    let b = h.partition_point(|s| s.t <= t1);
    &h[a..b]
}

/// (time, SI value) pairs of a channel inside a time span.
pub fn samples(g: &Game, ch: usize, t0: f64, t1: f64) -> Vec<(f64, f64)> {
    window_of(g.history(), t0, t1).iter().map(|s| (s.t, s.v[ch] as f64)).collect()
}

/// How long the chart keeps what it drew of a window that has not changed: the camera readings of a sample are filled in when
/// they reach Earth.
const CACHE_LIFE: std::time::Duration = std::time::Duration::from_secs(2);

/// What the chart drew last and what it was drawn from: going over millions of samples takes a good part of a frame, so it
/// is done again only when the window, the channel, the unit or the samples in it change, and at least every `CACHE_LIFE`.
pub struct ChartCache {
    samples: Samples,
    made: std::time::Instant,
    /// The largest reading of the window and its smallest positive one, SI.
    si: (f64, f64),
    /// The unit, the log scale and the number of pixel columns `agg` was gathered for.
    drawn: (String, bool, usize),
    agg: Aggregate,
}

#[cfg(test)]
impl ChartCache {
    /// How many readings the chart drew.
    pub fn drawn(&self) -> usize {
        self.agg.n
    }
}

/// The samples of a window of a chart: the vehicle, the channel, the span and the samples at its ends.
#[derive(PartialEq)]
struct Samples {
    vehicle: crate::comms::Node,
    sel: usize,
    t0: f64,
    t1: f64,
    len: usize,
    first: Option<(f64, f64)>,
    last: Option<(f64, f64)>,
}

/// What a chart draws of the readings in its window, gathered in one pass over them: the extremes and the sum of the
/// readings, the smallest and largest positive ones (for a log scale), the latest, the lowest, highest, sum and count in every
/// pixel column, and the readings themselves while they are few enough to be drawn one by one. Readings that are not finite
/// are left out.
struct Aggregate {
    n: usize,
    lo: f64,
    hi: f64,
    sum: f64,
    pos_lo: f64,
    pos_hi: f64,
    non_pos: bool,
    latest: Option<(f64, f64)>,
    cols: Vec<Option<(f64, f64, f64, u32)>>,
    few: Vec<(f64, f64)>,
}

impl Aggregate {
    /// The readings of a long window are gathered in parts on all the cores, joined in their order.
    fn of<T: Sync>(win: &[crate::sim::Stamped<T>], value: impl Fn(&crate::sim::Stamped<T>) -> f64 + Sync, columns: usize, col_of: impl Fn(f64) -> usize + Sync, few_max: usize) -> Aggregate {
        use rayon::prelude::*;
        const PART: usize = 1 << 16;
        if win.len() <= PART {
            return Aggregate::of_part(win, &value, columns, &col_of, few_max);
        }
        let parts: Vec<Aggregate> = win.par_chunks(PART).map(|p| Aggregate::of_part(p, &value, columns, &col_of, few_max)).collect();
        let mut parts = parts.into_iter();
        let mut a = parts.next().expect("a long window has parts");
        for b in parts {
            a.join(b, few_max);
        }
        a
    }

    /// The readings of `b`, all later than those of `a`, added to `a`.
    fn join(&mut self, b: Aggregate, few_max: usize) {
        if b.n == 0 {
            return;
        }
        (self.lo, self.hi, self.sum) = (self.lo.min(b.lo), self.hi.max(b.hi), self.sum + b.sum);
        (self.pos_lo, self.pos_hi, self.non_pos) = (self.pos_lo.min(b.pos_lo), self.pos_hi.max(b.pos_hi), self.non_pos || b.non_pos);
        self.latest = b.latest;
        for (c, d) in self.cols.iter_mut().zip(b.cols) {
            *c = match (*c, d) {
                (Some((l, h, s, n)), Some((l2, h2, s2, n2))) => Some((l.min(l2), h.max(h2), s + s2, n + n2)),
                (c, d) => c.or(d),
            };
        }
        self.few.extend(b.few.into_iter().take(few_max.saturating_sub(self.n)));
        self.n += b.n;
    }

    fn of_part<T>(win: &[crate::sim::Stamped<T>], value: &impl Fn(&crate::sim::Stamped<T>) -> f64, columns: usize, col_of: &impl Fn(f64) -> usize, few_max: usize) -> Aggregate {
        let mut a = Aggregate { n: 0, lo: f64::MAX, hi: f64::MIN, sum: 0.0, pos_lo: f64::MAX, pos_hi: 0.0, non_pos: false, latest: None, cols: vec![None; columns], few: Vec::new() };
        for s in win {
            let v = value(s);
            if !v.is_finite() {
                continue;
            }
            a.n += 1;
            (a.lo, a.hi, a.sum) = (a.lo.min(v), a.hi.max(v), a.sum + v);
            if v > 0.0 {
                (a.pos_lo, a.pos_hi) = (a.pos_lo.min(v), a.pos_hi.max(v));
            } else {
                a.non_pos = true;
            }
            a.latest = Some((s.t, v));
            let i = col_of(s.t);
            a.cols[i] = Some(match a.cols[i] {
                None => (v, v, v, 1),
                Some((l, h, sum, n)) => (l.min(v), h.max(v), sum + v, n + 1),
            });
            if a.n <= few_max {
                a.few.push((s.t, v));
            }
        }
        a
    }
}

pub fn charts(d: &mut Draw, g: &mut Game) {
    let c = &mut *d.c;
    c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    panel(c, LIST, &format!("{} CHANNELS", g.vehicle.short()));
    let row_h = ((LIST.h - 12) / NCH as i32).min(14);
    for (i, channel) in CHANNELS.iter().enumerate().take(NCH) {
        let y = LIST.y + 8 + i as i32 * row_h;
        let r = Rect::new(LIST.x + 2, y - 1, LIST.w - 4, row_h);
        if i == g.chart.sel {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL2);
        }
        d.ui.add(r, Act::Row(LIST_CHART, i));
        txt(c, LIST.x + 8, y, channel.name, if i == g.chart.sel { pal::AMBER } else { pal::TEXT });
    }
    let sel = g.chart.sel.min(NCH - 1);
    let def = &CHANNELS[sel];
    if let Some(newest) = g.history().last().map(|s| s.t) {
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
    // the samples in the window are read where they are, twice, and never copied: fourteen months are 3.7 million of them
    let cached = g.chart_cache.take();
    let win = window_of(g.history(), t0, t1);
    let want_log = log_on(d.prefs, sel);
    let window = Samples { vehicle: g.vehicle, sel, t0, t1, len: win.len(), first: win.first().map(|s| (s.t, s.known)), last: win.last().map(|s| (s.t, s.known)) };
    let cached = cached.filter(|c| c.samples == window && c.made.elapsed() < CACHE_LIFE);
    // the largest reading and the smallest positive one choose the unit
    let (max_abs, min_pos) = match &cached {
        Some(c) => c.si,
        None => {
            use rayon::prelude::*;
            let fold = |(m, p): (f64, f64), v: f64| (m.max(v.abs()), if v > 0.0 { p.min(v) } else { p });
            win.par_iter().with_min_len(1 << 16).map(|s| s.v[sel] as f64).filter(|v| v.is_finite()).fold(|| (0.0f64, f64::MAX), fold).reduce(|| (0.0f64, f64::MAX), |a, b| (a.0.max(b.0), a.1.min(b.1)))
        }
    };
    let mut axis = def.q.map(|q| d.prefs.units.axis(q, max_abs));
    if let (true, Some(q)) = (want_log && min_pos < f64::MAX, def.q) {
        axis = Some(log_axis_unit(&d.prefs.units, q, max_abs, min_pos));
    }
    let conv = |v: f64| axis.as_ref().map_or(v, |a| a.apply(v));
    let unit = axis.as_ref().map_or(def.unit.to_string(), |a| a.symbol.clone());
    let span = t1 - t0;
    let (pw, few_max) = (PLOT.w, (PLOT.w / 2) as usize);
    let col_of = |t: f64| ((((t - t0) / span) * (pw - 1) as f64).round() as i32).clamp(0, pw - 1) as usize;
    let drawn = (unit.clone(), want_log, pw as usize);
    let cache = match cached {
        Some(c) if c.drawn == drawn => c,
        c => ChartCache { agg: Aggregate::of(win, |s| conv(s.v[sel] as f64), pw as usize, col_of, few_max), samples: window, drawn, si: (max_abs, min_pos), made: c.map_or_else(std::time::Instant::now, |c| c.made) },
    };
    let agg = &cache.agg;

    big(c, LIST.right() + 14, CONTENT_Y + 6, def.name, pal::AMBER, 1, Align::Left);

    let (lo, hi) = if agg.n == 0 { (0.0, 1.0) } else { (agg.lo, agg.hi) };
    let (data_lo, data_hi) = (lo, hi);
    // a log scale that was asked for and has nothing positive to show is a linear one, and says so
    let log_axis = if want_log { YAxis::log_of(agg.pos_lo, agg.pos_hi, agg.non_pos) } else { None };
    let yax = log_axis.unwrap_or_else(|| YAxis::linear(lo, hi));
    // the latest reading is never rounder than the grid labels beside it (a reading that changes slowly, like the RTG's)
    let now_text = agg.latest.map_or("-".to_string(), |p| latest_text(axis.as_ref(), p.1, latest_decimals(def.decimals, &yax), &unit));
    txt_r(c, W as i32 - 8, CONTENT_Y + 10, &format!("latest {}", now_text), pal::TEXT);
    if want_log {
        let (note, colour) = if yax.is_log() { (if yax.has_zero_line() { "LOG SCALE, 0 on the bottom line" } else { "LOG SCALE" }, pal::CYAN) } else { ("LOG SCALE: no positive reading here", pal::AMBER) };
        txt(c, LIST.right() + 14 + def.name.chars().count() as i32 * 10 + 14, CONTENT_Y + 10, note, colour);
    }

    panel(c, PLOT, "");
    let (px, py, pw, ph) = (PLOT.x, PLOT.y, PLOT.w, PLOT.h);
    let ymap = |v: f64| py + ph - 1 - (yax.frac(v) * (ph - 2) as f64).round() as i32;
    let xmap = |t: f64| px + (((t - t0) / (t1 - t0)) * (pw - 1) as f64).round() as i32;
    // grid and labels
    for (v, label) in yax.ticks() {
        let y = ymap(v);
        c.hline(px + 1, y, pw - 2, pal::PANEL2);
        txt_r(c, px - 4, y - 6, &label, pal::DIM);
    }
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
        // a label at an edge of the screen stays whole
        let half = SMALL.width_of(&label, 1) as i32 / 2 + 1;
        c.text_aligned(x.clamp(half, W as i32 - half), py + ph + 3, &label, pal::DIM, &SMALL, 1, Align::Center);
    }
    // the curve: one min-max bar per pixel column, joined by a line through the means
    c.set_clip(px + 1, py + 1, pw - 2, ph - 2);
    if agg.n >= 2 && agg.n <= few_max {
        let line: Vec<(i32, i32)> = agg.few.iter().map(|p| (xmap(p.0), ymap(p.1))).collect();
        c.polyline(&line, pal::GREEN);
        for p in &line {
            c.fill_rect(p.0 - 1, p.1 - 1, 3, 3, pal::GREEN);
        }
    } else {
        let mut prev: Option<(i32, i32)> = None;
        for (i, col) in agg.cols.iter().enumerate() {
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
    let nearest = |tt: f64| {
        let i = win.partition_point(|s| s.t < tt);
        let value = |k: usize| Some((win[k].t, conv(win[k].v[sel] as f64))).filter(|p| p.1.is_finite());
        let before = (0..i).rev().find_map(value);
        let after = (i..win.len()).find_map(value);
        match (before, after) {
            (Some(b), Some(a)) => Some(if (tt - b.0).abs() < (a.0 - tt).abs() { b } else { a }),
            (b, a) => b.or(a),
        }
    };
    if let Some((ts, vs)) = PLOT.contains(mx, my).then(|| nearest(t0 + (mx - px) as f64 / (pw - 1) as f64 * span)).flatten() {
        let x = xmap(ts);
        c.vline(x, py + 1, ph - 2, pal::AMBER);
        c.disc(x, ymap(vs), 3, pal::AMBER);
        let label = format!("{}  {} {}", utc(ts), yax.fmt(vs), unit);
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
        d.ui.button(c, Rect::new(LIST.right() + 14 + i as i32 * 62, y, 60, 18), window_label(i), Act::Key(Key::Char(char::from(b'1' + i as u8)), Mods::NONE), g.chart.window == i && g.chart.custom_s <= 0.0);
    }
    let bx = LIST.right() + 14;
    for (i, (label, key, m)) in [("<<", Key::Left, Mods::SHIFT), ("<", Key::Left, Mods::NONE), (">", Key::Right, Mods::NONE), (">>", Key::Right, Mods::SHIFT), ("NOW", Key::End, Mods::NONE)].iter().enumerate() {
        d.ui.button(c, Rect::new(bx + i as i32 * 44, y + 24, 40, 18), label, Act::Key(*key, *m), false);
    }
    d.ui.button(c, Rect::new(bx + 224, y + 24, 52, 18), "OLDEST", Act::Key(Key::Home, Mods::NONE), false);
    d.ui.button(c, Rect::new(bx + 280, y + 24, 52, 18), "U UNIT", Act::Key(Key::Char('u'), Mods::NONE), false);
    let log_button = Rect::new(bx + 336, y + 24, 52, 18);
    if log_scale_ok(sel) {
        d.ui.button(c, log_button, "L LOG", Act::Key(Key::Char('l'), Mods::NONE), want_log);
    } else {
        c.fill_rect(log_button.x, log_button.y, log_button.w, log_button.h, pal::PANEL);
        c.frame(log_button.x, log_button.y, log_button.w, log_button.h, pal::BORDER);
        c.text_aligned(log_button.x + log_button.w / 2, log_button.y + (log_button.h - SMALL.h as i32) / 2, "L n/a", pal::DIM, &SMALL, 1, Align::Center);
        d.ui.add(log_button, Act::Key(Key::Char('l'), Mods::NONE));
    }
    // the length of the window: a tenth shorter or longer at a click, Shift for three times, Ctrl for a hundredth
    d.ui.button(c, Rect::new(bx + 396, y + 24, 24, 18), "-", Act::Key(Key::Char('-'), Mods::NONE), false);
    d.ui.button(c, Rect::new(bx + 424, y + 24, 24, 18), "+", Act::Key(Key::Char('+'), Mods::NONE), false);
    d.ui.button(c, Rect::new(bx + 452, y + 24, 68, 18), "E TYPE", Act::Key(Key::Char('e'), Mods::NONE), false);
    // statistics
    if agg.n > 0 {
        let mean = agg.sum / agg.n as f64;
        let st = format!("min {}  max {}  mean {} {}   {} samples, one every 10 s", yax.fmt(data_lo), yax.fmt(data_hi), yax.fmt(mean), unit, agg.n);
        txt(c, LIST.right() + 14, y + 50, &st, pal::TEXT);
    }
    let back = (last - t1).max(0.0);
    txt(c, LIST.right() + 14, y + 64, &format!("{} - {}   window {}   back {}   history {}", utc(t0), utc(t1), fmt_duration(t1 - t0), if back < 1.0 { "0 (live)".to_string() } else { fmt_duration(back) }, fmt_duration(last - first)), pal::DIM);
    for (i, line) in KEYS_HELP.iter().enumerate() {
        txt(c, LIST.right() + 14, y + 77 + i as i32 * 13, line, pal::DIM);
    }
    g.chart_cache = Some(cache);
}

/// The lines of keys under the chart; the last stays short of the red button that can be on the right of it.
const KEYS_HELP: [&str; 3] = [
    "Up/Down: channel   1-7: window   +/-: shorter/longer   E: type length, days back",
    "Left/Right: scroll   End: live   Home: oldest   Shift: big steps   Ctrl: the finest",
    "U: unit   L: log scale (not for signed readings)",
];

/// How far the window scrolls on a press of an arrow, as a part of its length.
fn scroll_part(pace: Pace) -> f64 {
    pace.pick(0.005, 0.05, 0.5)
}

pub fn charts_key(g: &mut Game, prefs: &mut Prefs, k: Key, m: Mods) -> bool {
    let span = visible_span(g).map_or(300.0, |s| s.1 - s.0);
    match k {
        Key::Up => g.chart.sel = (g.chart.sel + NCH - 1) % NCH,
        Key::Down => g.chart.sel = (g.chart.sel + 1) % NCH,
        Key::PageUp => g.chart.sel = (g.chart.sel + NCH - 8) % NCH,
        Key::PageDown => g.chart.sel = (g.chart.sel + 8) % NCH,
        Key::Char(c @ '1'..='7') => g.chart.set_preset(c as usize - '1' as usize),
        Key::Left => g.chart.back_s += span * scroll_part(m.pace()),
        Key::Right => g.chart.back_s = (g.chart.back_s - span * scroll_part(m.pace())).max(0.0),
        Key::End => g.chart.back_s = 0.0,
        Key::Home => g.chart.back_s = f64::MAX / 4.0,
        Key::Char('u') => {
            if let Some(q) = CHANNELS[g.chart.sel].q {
                prefs.units.cycle(q);
            }
        }
        Key::Char('l') => {
            let name = CHANNELS[g.chart.sel].name;
            if log_scale_ok(g.chart.sel) {
                prefs.chart_log ^= 1 << g.chart.sel;
                g.say(&format!("{}: {} scale", name, if log_on(prefs, g.chart.sel) { "log" } else { "linear" }));
            } else {
                g.say(&format!("{}: a log scale is for readings that are never negative", name));
            }
        }
        Key::Char('+') | Key::Char('=') => {
            let all = history_s(g);
            g.chart.zoom_window(false, m.pace(), all)
        }
        Key::Char('-') | Key::Char('_') => {
            let all = history_s(g);
            g.chart.zoom_window(true, m.pace(), all)
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_window_gathered_on_all_the_cores_is_what_one_pass_over_it_gathers() {
        use crate::sim::Stamped;
        let n = 300_017;
        // whole numbers, so that sums do not depend on their order; some readings are missing, some negative or zero
        let win: Vec<Stamped<[f32; 1]>> = (0..n).map(|k| Stamped { t: k as f64 * 10.0, known: 0.0, v: [if k % 97 == 5 { f32::NAN } else { (k % 1013) as f32 - 300.0 }] }).collect();
        let (t0, t1) = (win[0].t, win[n - 1].t);
        let col_of = |t: f64| (((t - t0) / (t1 - t0)) * 539.0).round() as usize;
        let value = |s: &Stamped<[f32; 1]>| s.v[0] as f64 * 2.0;
        let whole = Aggregate::of(&win, value, 540, col_of, 270);
        let one = Aggregate::of_part(&win, &value, 540, &col_of, 270);
        assert_eq!((whole.n, whole.lo, whole.hi, whole.sum, whole.pos_lo, whole.pos_hi, whole.non_pos, whole.latest), (one.n, one.lo, one.hi, one.sum, one.pos_lo, one.pos_hi, one.non_pos, one.latest));
        assert_eq!(whole.cols, one.cols);
        assert_eq!(whole.few, one.few);
        assert_eq!((whole.n, whole.few.len(), whole.latest), ((0..n).filter(|k| k % 97 != 5).count(), 270, Some((t1, ((n - 1) % 1013) as f64 * 2.0 - 600.0))));
    }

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
    fn the_latest_reading_is_never_rounder_than_the_grid_labels_beside_it() {
        use crate::telemetry::{ch, CHANNELS};
        use crate::units::{Quantity, Units};
        // a day of the RTG output: it falls by about a watt, which the grid shows in the fourth decimal of a kilowatt
        let m = Units::new();
        let ax = m.axis(Quantity::Power, 51_999.08);
        let (lo, hi) = (ax.apply(51_997.91), ax.apply(51_999.08));
        let yax = YAxis::linear(lo, hi);
        assert_eq!(yax.label_decimals(), 4);
        let dec = latest_decimals(CHANNELS[ch::POWER_RTG].decimals, &yax);
        assert_eq!(latest_text(Some(&ax), lo, dec, &ax.symbol), "51.9979 kW", "not 52.0 kW");
        assert_ne!(latest_text(Some(&ax), lo, dec, &ax.symbol), latest_text(Some(&ax), hi, dec, &ax.symbol));
        // a reading that spans much more keeps its own decimals, and a log axis adds none
        assert_eq!(latest_decimals(CHANNELS[ch::PRESSURE].decimals, &YAxis::linear(600.0, 700.0)), CHANNELS[ch::PRESSURE].decimals);
        assert_eq!(latest_decimals(1, &YAxis::log(&[1e-3, 1.0]).unwrap()), 1);
    }

    #[test]
    fn window_names_cover_every_window() {
        assert_eq!(CHART_WINDOWS_S.len(), 7);
        assert_eq!(window_label(0), "5 MIN");
        assert_eq!(window_label(6), "ALL");
    }

    fn labels(a: &YAxis) -> Vec<String> {
        a.ticks().into_iter().map(|t| t.1).collect()
    }

    #[test]
    fn only_readings_that_are_never_negative_can_have_a_log_scale() {
        let no: Vec<usize> = (0..NCH).filter(|c| !log_scale_ok(*c)).collect();
        assert_eq!(no, [ch::AIR_TEMP, ch::GROUND_TEMP, ch::WIND_DIR, ch::LV, ch::ALTITUDE, ch::LON, ch::LAT, ch::PITCH, ch::ROLL, ch::SUN_ELEV, ch::CAM_AZ, ch::CAM_EL]);
        assert!(!log_scale_ok(NCH) && !log_scale_ok(usize::MAX));
        for c in [ch::LIGHT, ch::PRESSURE, ch::DUST, ch::RADIATION, ch::UV, ch::UV_BC, ch::WIND, ch::SPEED, ch::POWER_USE, ch::EARTH_DIST, ch::LINK_Q, ch::CO2, ch::CAM_MAST, ch::CAM_FOV] {
            assert!(log_scale_ok(c), "{}", CHANNELS[c].name);
        }
        assert!(NCH - no.len() > NCH / 2, "a log scale is there for most of the charts");
        // the mask of the preferences is what turns it on, and a mask from a hand-edited file cannot turn it on where it makes no sense
        let mut p = Prefs::default();
        assert!((0..NCH).all(|c| !log_on(&p, c)), "every chart is linear at first");
        p.chart_log = 1 << ch::LIGHT | 1 << ch::AIR_TEMP;
        assert!(log_on(&p, ch::LIGHT) && !log_on(&p, ch::AIR_TEMP) && !log_on(&p, ch::PRESSURE));
    }

    #[test]
    fn a_linear_axis_is_what_the_charts_always_had() {
        let a = YAxis::linear(0.0, 100.0);
        assert_eq!(labels(&a), ["-20", "0", "20", "40", "60", "80", "100", "120"]);
        assert_eq!((a.frac(-20.0), a.frac(120.0), a.frac(50.0)), (0.0, 1.0, 0.5));
        assert!(!a.is_log() && !a.has_zero_line());
        assert_eq!(a.fmt(12.3456), "12");
        // a flat line gets room around it, and an empty chart an axis from 0 to 1
        let flat = YAxis::linear(5.0, 5.0);
        assert!(flat.frac(5.0) > 0.3 && flat.frac(5.0) < 0.7 && flat.ticks().len() >= 2);
        assert!(YAxis::linear(0.0, 1.0).ticks().len() >= 2);
        // readings below zero are on a linear axis, whatever the log asks for
        assert_eq!(YAxis::log(&[-3.0, 0.0]).map(|a| a.is_log()), None);
    }

    #[test]
    fn a_log_axis_has_the_same_distance_between_decades_and_a_line_at_every_power_of_ten() {
        let a = YAxis::log(&[0.0003, 0.5, 40.0, 60_000.0]).expect("positive readings");
        assert!(a.is_log() && !a.has_zero_line());
        let f = |v: f64| a.frac(v);
        let (d1, d2, d3) = (f(10.0) - f(1.0), f(1000.0) - f(100.0), f(1.0) - f(0.1));
        assert!((d1 - d2).abs() < 1e-12 && (d1 - d3).abs() < 1e-12, "{} {} {}", d1, d2, d3);
        assert!(f(0.0003) > 0.0 && f(60_000.0) < 1.0 && f(0.0003) < f(0.5) && f(0.5) < f(40.0) && f(40.0) < f(60_000.0), "room above and below the readings");
        assert_eq!((f(0.0), f(-5.0), f(f64::MIN_POSITIVE / 1e300)), (0.0, 0.0, 0.0), "what is not positive is at the bottom");
        // eight decades: a line and a label at every power of ten, and nothing else
        assert_eq!(labels(&a), ["0.0001", "0.001", "0.01", "0.1", "1", "10", "100", "1000", "10000", "100000"]);
        let t = a.ticks();
        assert!(t.windows(2).all(|w| w[0].0 < w[1].0), "from the bottom up");
        assert!(t.iter().all(|(v, _)| f(*v) >= 0.0 && f(*v) <= 1.0));
        assert!(((f(t[1].0) - f(t[0].0)) - d1).abs() < 1e-12, "the lines are a decade apart");
        assert_eq!((a.fmt(54_321.0), a.fmt(12.3456), a.fmt(0.0003), a.fmt(1.5e-6), a.fmt(2.5e9)), ("54321".to_string(), "12.3".to_string(), "0.000300".to_string(), "1.50e-6".to_string(), "2.50e9".to_string()));
    }

    #[test]
    fn a_log_axis_over_a_few_decades_or_less_has_lines_between_the_powers_of_ten() {
        assert_eq!(labels(&YAxis::log(&[2.0, 300.0]).unwrap()), ["2", "5", "10", "20", "50", "100", "200"]);
        assert_eq!(labels(&YAxis::log(&[3.0, 9.0]).unwrap()), ["3", "4", "5", "6", "7", "8", "9"]);
        // a reading that does not change is in the middle with a few lines around it
        let flat = YAxis::log(&[5.0, 5.0, 5.0]).unwrap();
        assert!((flat.frac(5.0) - 0.5).abs() < 1e-9);
        assert_eq!(labels(&flat), ["4", "5", "6", "7"]);
        // a single positive reading among the zeros still has an axis
        assert!(YAxis::log(&[0.0, 0.0, 7.0]).is_some());
        for none in [&[][..], &[0.0, 0.0][..], &[-1.0, 0.0][..]] {
            assert!(YAxis::log(none).is_none(), "{:?}: a log scale has nothing to show", none);
        }
    }

    #[test]
    fn zero_has_no_logarithm_so_it_is_the_bottom_line_below_the_smallest_reading() {
        let a = YAxis::log(&[0.0, 0.01, 3.0, 100.0]).unwrap();
        assert!(a.has_zero_line());
        let t = a.ticks();
        assert_eq!((t[0].0, t[0].1.as_str()), (0.0, "0"), "the first line is the zero line");
        assert_eq!((a.frac(0.0), a.frac(-2.0)), (0.0, 0.0));
        assert!(a.frac(0.01) > 0.1, "a gap between the zero line and the smallest reading: {}", a.frac(0.01));
        assert!(t[1..].iter().all(|(v, _)| a.frac(*v) >= 0.05), "no label sits on the label of the zero line");
        // without zeros the same readings have no such line, and no gap
        let b = YAxis::log(&[0.01, 3.0, 100.0]).unwrap();
        assert!(!b.has_zero_line() && b.frac(0.01) < a.frac(0.01));
        assert!(b.ticks().iter().all(|t| t.1 != "0"));
    }

    #[test]
    fn a_log_axis_over_very_many_decades_skips_powers_of_ten_to_keep_its_labels_apart() {
        let a = YAxis::log(&[1e-12, 1e12]).unwrap();
        let l = labels(&a);
        assert!(l.len() <= 13 && l.len() >= 6, "{:?}", l);
        assert!(l.contains(&"1e-12".to_string()) && l.contains(&"1e12".to_string()) && l.contains(&"1".to_string()), "{:?}", l);
    }

    #[test]
    fn the_unit_of_a_log_axis_keeps_the_smallest_reading_readable() {
        let m = Units::new();
        let symbol = |max: f64, min: f64| log_axis_unit(&m, Quantity::Illuminance, max, min).symbol;
        assert_eq!(symbol(5e4, 3e-4), "lx", "a day and a night: 0.0003 lx and not 3e-7 klx");
        assert_eq!(symbol(779.0, 3e-4), "lx");
        assert_eq!(symbol(5e4, 100.0), "klx", "the prefix a linear chart has, when the smallest reading reads well in it");
        assert_eq!(symbol(5e4, 3e-7), "mlx", "and a smaller one when the smallest still would not");
        assert_eq!(symbol(2e-3, 3e-4), "mlx", "a dark night only");
        // a unit without prefixes is the same whatever the readings
        let slope = |max: f64, min: f64| log_axis_unit(&m, Quantity::Slope, max, min).symbol;
        assert_eq!(slope(0.5, 1e-9), slope(0.5, 0.1));
    }

    #[test]
    fn grid_line_labels_and_readings_of_a_log_axis_are_plain_numbers_until_they_get_long() {
        for (digit, exp, text) in [(1, 0, "1"), (5, 3, "5000"), (2, -1, "0.2"), (3, -4, "0.0003"), (9, -4, "0.0009"), (1, 6, "1000000"), (1, -5, "1e-5"), (2, 7, "2e7"), (7, -12, "7e-12")] {
            assert_eq!(fmt_log_tick(digit, exp), text);
        }
        for (v, text) in [(0.0, "0"), (12.3456, "12.3"), (1.0, "1.00"), (999.9, "1000"), (54_321.0, "54321"), (0.0003, "0.000300"), (1.0e-6, "1.00e-6"), (2.5e9, "2.50e9"), (-5.0, "-5.00"), (f64::NAN, "0")] {
            assert_eq!(fmt_log_value(v), text);
        }
    }
}

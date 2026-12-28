use super::*;
use crate::gfx::Color;
use crate::memcap::{reserve, Cached as Stored, Work};
use std::sync::Weak;

struct Inputs {
    terrain: Terrain,
    overview: Option<Arc<Overview>>,
    mid: Option<Arc<Mid>>,
    models: Vec<Arc<Generator>>,
}

pub(crate) struct MapInput<'a> {
    pub terrain: &'a Terrain,
    pub overview: Option<Arc<Overview>>,
    pub mid: Option<Arc<Mid>>,
    pub models: Vec<Arc<Generator>>,
}

struct DataKey {
    terrain: crate::terrain::Stamp,
    models: Vec<Weak<Generator>>,
    overview: Option<Weak<Overview>>,
    mid: Option<Weak<Mid>>,
}

impl MapInput<'_> {
    pub fn sources(&self) -> Sources<'_> {
        Sources { terrain: self.terrain, overview: self.overview.as_deref(), mid: self.mid.as_deref(), models: &self.models }
    }

    fn snapshot(&self) -> Inputs {
        Inputs { terrain: self.terrain.snapshot(), overview: self.overview.clone(), mid: self.mid.clone(), models: self.models.clone() }
    }

    fn key(&self) -> DataKey {
        DataKey {
            terrain: self.terrain.stamp(), models: self.models.iter().map(Arc::downgrade).collect(),
            overview: self.overview.as_ref().map(Arc::downgrade), mid: self.mid.as_ref().map(Arc::downgrade),
        }
    }

    fn current(&self, key: &DataKey) -> bool {
        key.terrain.matches(self.terrain) && self.same_maps(key)
    }

    fn current_sheet(&self, key: &Key) -> bool {
        // IR comes from the mosaics and the generator. Scrolling the rover's elevation grid does not change it.
        if matches!(key.layer, Layer::IrDay | Layer::IrNight)
            || (key.layer != Layer::Elevation && key.geom.source_mpp() > GEN_FP_M) {
            key.data.terrain.same_sources(self.terrain) && self.same_maps(&key.data)
        } else {
            self.current(&key.data)
        }
    }

    fn same_maps(&self, key: &DataKey) -> bool {
        key.overview.as_ref().map(Weak::as_ptr) == self.overview.as_ref().map(Arc::as_ptr)
            && key.mid.as_ref().map(Weak::as_ptr) == self.mid.as_ref().map(Arc::as_ptr)
            && key.models.len() == self.models.len()
            && key.models.iter().zip(&self.models).all(|(m, g)| m.as_ptr() == Arc::as_ptr(g))
    }
}

impl Inputs {
    fn sources(&self) -> Sources<'_> {
        Sources { terrain: &self.terrain, overview: self.overview.as_deref(), mid: self.mid.as_deref(), models: &self.models }
    }
}

struct Key {
    layer: Layer,
    geom: Geom,
    data: DataKey,
}

impl Geom {
    fn offset(&self, view: Geom) -> (i32, i32) {
        let (cx, cy) = self.to_px(view.lon_c, view.lat_c);
        ((cx - view.w as f64 / 2.0).round() as i32, (cy - view.h as f64 / 2.0).round() as i32)
    }

    fn covers(&self, view: Geom, margin: i32) -> bool {
        let g = self;
        if (g.ppd - view.ppd).abs() >= 1e-9 || g.pole != view.pole || g.lon_up != view.lon_up
            || (g.cos_c / view.cos_c - 1.0).abs() >= 0.002 {
            return false;
        }
        let (x, y) = self.offset(view);
        x >= margin && y >= margin && x + view.w <= g.w - margin && y + view.h <= g.h - margin
    }
}

struct Sheet {
    pixels: Vec<Color>,
    range: Option<(f32, f32)>,
    complete: bool,
}

pub(super) struct Scroll {
    source: Arc<Sheet>,
    width: i32,
    offset: (i32, i32),
}

impl Scroll {
    fn aligned(src: Geom, want: Geom, source: Arc<Sheet>) -> Option<(Geom, Self)> {
        if !source.complete || source.range.is_some() || src.filter_width != 1.0 || want.filter_width != 1.0
            || src.ppd != want.ppd || src.pole != want.pole || src.lon_up != want.lon_up
            || (src.cos_c / want.cos_c - 1.0).abs() * want.w as f64 > 0.1 {
            return None;
        }
        let (x, y) = src.offset(want);
        if x <= -want.w || x >= src.w || y <= -want.h || y >= src.h { return None; }
        // Keep the old grid phase so that the retained pixels and the new strips meet without resampling.
        let (lon_c, lat_c) = src.to_lonlat(x as f64 + want.w as f64 / 2.0, y as f64 + want.h as f64 / 2.0);
        let geom = Geom { lon_c, lat_c, cos_c: src.cos_c, ..want };
        if !geom.covers(want, 0) { return None; }
        Some((geom, Self { source, width: src.w, offset: (x, y) }))
    }

    pub(super) fn copy(&self, y: usize, row: &mut [u8]) -> std::ops::Range<usize> {
        let (dx, dy) = self.offset;
        let y = y as i32 + dy;
        let pixels = &self.source.pixels;
        if y < 0 || y as usize >= pixels.len() / self.width as usize { return 0..0; }
        let start = (-dx).max(0) as usize;
        let end = ((self.width - dx) as usize).min(row.len() / 3);
        let from = (y * self.width + dx.max(0)) as usize;
        for (out, &p) in row[3 * start..3 * end].chunks_exact_mut(3).zip(&pixels[from..]) {
            out.copy_from_slice(&crate::gfx::unpack(p));
        }
        start..end
    }
}

fn interpolate(a: Color, b: Color, t: u32) -> Color {
    let pair = |x: u32, y: u32| (((x & 0xff00ff) * (256 - t) + (y & 0xff00ff) * t + 0x800080) >> 8) & 0xff00ff;
    pair(a, b) | (pair(a >> 8, b >> 8) << 8)
}

impl Sheet {
    fn overlap(&self, src: Geom, view: Geom, canvas: &mut Canvas, pos: (i32, i32)) -> bool {
        if !self.complete || src.pole != view.pole || src.lon_up != view.lon_up || src.source_mpp() > 3.0 * view.source_mpp() {
            return false;
        }
        let sy = src.ppd / view.ppd;
        let sx = sy * src.cos_c / view.cos_c;
        if !(0.35..=3.0).contains(&sy) || !(0.35..=3.0).contains(&sx) { return false; }
        let (cx, cy) = src.to_px(view.lon_c, view.lat_c);
        let axis = |c: f64, scale: f64, n: i32, len: i32| {
            let origin = c - scale * (n as f64 - 1.0) / 2.0;
            let edge = |p: f64| ((p - origin) / scale).ceil().clamp(0.0, n as f64) as i32;
            (origin, edge(0.0)..edge(len as f64))
        };
        let (ox, xs) = axis(cx, sx, view.w, src.w);
        let (oy, ys) = axis(cy, sy, view.h, src.h);
        if xs.is_empty() || ys.is_empty() { return false; }
        if self.range.is_some() && (xs.len() != view.w as usize || ys.len() != view.h as usize) { return false; }
        let size = (view.w, view.h);
        if (sx - 1.0).abs() < 0.002 && sy == 1.0 {
            canvas.blit_packed(pos, size, (src.w, src.h), src.offset(view), &self.pixels);
            return true;
        }
        let at = |v: f64, n: i32| {
            let last = (n - 1) as usize;
            let p = (v - 0.5).clamp(0.0, last as f64);
            (p as usize, (p as usize + 1).min(last), (p.fract() * 256.0).round() as u32)
        };
        let x0 = xs.start;
        let columns: Vec<_> = xs.map(|i| at(ox + i as f64 * sx, src.w)).collect();
        let mut row = vec![0; columns.len()];
        for j in ys {
            let (y, y1, t) = at(oy + j as f64 * sy, src.h);
            let line = |y| &self.pixels[y * src.w as usize..][..src.w as usize];
            let (a, b) = (line(y), line(y1));
            for (p, &(x, x1, u)) in row.iter_mut().zip(&columns) {
                *p = interpolate(interpolate(a[x], a[x1], u), interpolate(b[x], b[x1], u), t);
            }
            canvas.blit_packed(pos, size, (row.len() as i32, 1), (-x0, -j), &row);
        }
        true
    }
}

fn expand(grid: &[Color], sw: usize, sh: usize, w: usize, h: usize) -> Vec<Color> {
    let axis = |x: usize, source: usize, dest: usize| {
        let v = ((x as f64 + 0.5) * source as f64 / dest as f64 - 0.5).clamp(0.0, (source - 1) as f64);
        (v as usize, (v as usize + 1).min(source - 1), (v.fract() * 256.0).round() as u32)
    };
    let columns: Vec<_> = (0..w).map(|x| axis(x, sw, w)).collect();
    let mut top = vec![0; w];
    let mut bottom = vec![0; w];
    let mut last = None;
    let mut result = vec![0; w * h];
    let fill = |row: &mut [Color], y| {
        for (c, &(x, x1, t)) in row.iter_mut().zip(&columns) {
            *c = interpolate(grid[y * sw + x], grid[y * sw + x1], t);
        }
    };
    for (i, row) in result.chunks_exact_mut(w).enumerate() {
        let (y, y1, t) = axis(i, sh, h);
        if last != Some((y, y1)) {
            if last.is_some_and(|(_, prev)| prev == y) {
                std::mem::swap(&mut top, &mut bottom);
            } else {
                fill(&mut top, y);
            }
            fill(&mut bottom, y1);
            last = Some((y, y1));
        }
        for ((target, &a), &b) in row.iter_mut().zip(&top).zip(&bottom) {
            *target = interpolate(a, b, t);
        }
    }
    result
}

fn preview(geom: Geom, layer: Layer, src: &Sources) -> Arc<[Color]> {
    let (w, h) = (geom.w as usize, geom.h as usize);
    let stride = (OVERVIEW_M / geom.m_per_px() / 2.0).clamp((w.max(h) as f64 / 96.0).max(1.0), w.max(h) as f64);
    let (sw, sh) = ((w as f64 / stride).ceil().max(8.0) as usize, (h as f64 / stride).ceil().max(8.0) as usize);
    let mut pixels = Vec::with_capacity(sw * sh);
    for j in 0..sh {
        for i in 0..sw {
            let x = (i as f64 + 0.5) * w as f64 / sw as f64;
            let y = (j as f64 + 0.5) * h as f64 / sh as f64;
            let (lon, lat) = geom.to_lonlat(x, y);
            let [r, g, b] = if geom.on_planet(x, y) {
                src.pixel_from(Src::Overview, layer, lon, lat, geom.m_per_px(), None, &mut None)
            } else { [0; 3] };
            pixels.push(crate::gfx::rgb(r, g, b));
        }
    }
    expand(&pixels, sw, sh, w, h).into()
}

struct Backdrop {
    geom: Geom,
    layer: Layer,
    source: Weak<Overview>,
    pixels: Stored<[Color]>,
}

struct Job {
    key: Arc<Key>,
    stop: Arc<AtomicBool>,
    receive: Receiver<Stored<Sheet>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Job {
    fn start(key: Key, inputs: Inputs, scroll: Option<Scroll>) -> Self {
        let (send, receive) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let job = Self { key: Arc::new(key), stop: stop.clone(), receive };
        let (layer, geom) = (job.key.layer, job.key.geom);
        rayon::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let src = inputs.sources();
                let send_sheet = |r: &Raster, complete| {
                    if stop.load(Ordering::Relaxed) { return false; }
                    let (w, h) = (geom.w as usize, geom.h as usize);
                    let _painting = reserve(Work::Frame, w * h * 4);
                    let mut pixels: Vec<_> = r.rgb.chunks_exact(3).map(|c| crate::gfx::rgb(c[0], c[1], c[2])).collect();
                    if (r.geom.w, r.geom.h) != (geom.w, geom.h) {
                        pixels = expand(&pixels, r.geom.w as usize, r.geom.h as usize, w, h);
                    }
                    let sheet = Arc::new(Sheet { pixels, range: r.range, complete });
                    let bytes = sheet.pixels.capacity() * std::mem::size_of::<Color>();
                    send.send(Stored::new(&sheet, bytes)).is_ok()
                };
                let stride = sampling(geom);
                let grid = Geom {
                    w: geom.w / stride, h: geom.h / stride,
                    ppd: geom.ppd / stride as f64, filter_width: geom.filter_width / stride as f64, ..geom
                };
                let count = grid.w as usize * grid.h as usize;
                let _rows = reserve(Work::Frame, count * 4);
                let (mut base, mask) = base_rows(layer, grid, &src, &stop, scroll.as_ref());
                if !send_sheet(&base, mask.is_none()) { return; }
                let Some(mask) = mask else { return };
                for (g, remote, code) in models_of(&src, &mask) {
                    let rover = remote.then_some(inputs.terrain.gen.world);
                    if gen_pixels(&mut base, &g, rover, layer, &mask, code, &stop).is_none() { return; }
                }
                send_sheet(&base, true);
            }));
            if result.is_err() { eprintln!("Map calculation interrupted"); }
        });
        job
    }
}

fn sampling(view: Geom) -> i32 {
    (view.filter_width * 0.5).clamp(1.0, 16.0) as i32
}

struct Query<T, R> {
    place: T,
    data: DataKey,
    stop: Arc<AtomicBool>,
    receive: Receiver<R>,
    value: Option<R>,
}

impl<T, R> Drop for Query<T, R> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl<T: PartialEq + Send + Clone + 'static, R: Send + 'static> Query<T, R> {
    fn get<'a>(slot: &'a mut Option<Self>, data: &MapInput, place: T, f: impl FnOnce(&Sources, T, &AtomicBool) -> R + Send + 'static) -> Option<&'a R> {
        if let Some(q) = slot {
            let current = q.place == place && data.current(&q.data) && !q.stop.load(Ordering::Relaxed);
            if q.value.is_none() {
                match q.receive.try_recv() {
                    Ok(value) => q.value = Some(value),
                    Err(TryRecvError::Empty) => {
                        if !current { q.stop.store(true, Ordering::Relaxed); }
                        return None;
                    }
                    Err(TryRecvError::Disconnected) => {}
                }
            }
            if current && q.value.is_some() { return slot.as_ref()?.value.as_ref(); }
        }
        let (send, receive) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        *slot = Some(Self { place: place.clone(), data: data.key(), stop: stop.clone(), receive, value: None });
        let inputs = data.snapshot();
        rayon::spawn(move || {
            if stop.load(Ordering::Relaxed) { return; }
            if let Ok(result) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&inputs.sources(), place, &stop))) {
                let _ = send.send(result);
            }
        });
        None
    }
}

type Place = (f64, f64);

#[derive(Default)]
pub(super) struct Live {
    cursor: Option<Query<Place, (f32, f32)>>,
    profile: Option<Query<Vec<Place>, Vec<ProfilePt>>>,
    job: Option<Job>,
    backdrop: Option<Backdrop>,
    sheets: Vec<(Arc<Key>, Stored<Sheet>)>,
    pub(super) range: Option<(f32, f32)>,
}

impl Live {
    #[cfg(test)]
    pub(super) fn completed_rgb(&self) -> Option<Vec<u8>> {
        if self.working() { return None; }
        let sheet = self.sheets.first()?.1.get()?;
        sheet.complete.then(|| sheet.pixels.iter().flat_map(|&p| crate::gfx::unpack(p)).collect())
    }

    pub(super) fn working(&self) -> bool {
        self.job.is_some()
    }

    fn leave(&mut self) {
        if let Some(job) = &self.job { job.stop.store(true, Ordering::Relaxed); }
        if let Some(q) = &self.cursor { q.stop.store(true, Ordering::Relaxed); }
        if let Some(q) = &self.profile { q.stop.store(true, Ordering::Relaxed); }
    }

    pub(super) fn forget(&mut self) {
        self.leave();
        self.sheets.clear();
        self.backdrop = None;
        self.range = None;
    }

    fn install(sheets: &mut Vec<(Arc<Key>, Stored<Sheet>)>, key: &Arc<Key>, sheet: Stored<Sheet>) {
        let Some(incoming) = sheet.get() else { return };
        // A scrolling view can use its previous sheet without displacing all the other zooms.
        let mut finished = usize::from(incoming.complete);
        let mut same_zoom = finished;
        sheets.retain(|(old, prev)| {
            if Arc::ptr_eq(old, key) || !prev.get().is_some_and(|s| s.complete) { return false; }
            if old.layer != key.layer { return true; }
            if (old.geom.ppd - key.geom.ppd).abs() < 1e-9 {
                same_zoom += 1;
                if same_zoom > 2 { return false; }
            }
            finished += 1;
            finished <= EXTENTS_KM.len() + 1
        });
        sheets.insert(0, (key.clone(), sheet));
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        loop {
            match job.receive.try_recv() {
                Ok(sheet) => {
                    if job.stop.load(Ordering::Relaxed) { continue; }
                    Self::install(&mut self.sheets, &job.key, sheet);
                }
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    break;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
    }
}

impl MapState {
    pub(crate) fn leave(&mut self) {
        if let Some(live) = &mut self.live { live.leave(); }
    }

    pub(crate) fn read_at(&mut self, data: &MapInput, point: Place) -> Option<(f32, f32)> {
        let read = |s: &Sources, (lon, lat): Place, _: &AtomicBool| (s.elevation(lon, lat), s.slope(lon, lat));
        match &mut self.live {
            Some(live) => Query::get(&mut live.cursor, data, point, read).copied(),
            None => Some(read(&data.sources(), point, &AtomicBool::new(false))),
        }
    }

    pub(crate) fn route(&mut self, data: &MapInput, route: &[Place]) -> Option<Vec<ProfilePt>> {
        match &mut self.live {
            Some(live) => Query::get(&mut live.profile, data, route.to_vec(), |src, points, stop| {
                profile_with(&points, 200, |lon, lat| (!stop.load(Ordering::Relaxed)).then(|| src.elevation(lon, lat)))
            }).cloned(),
            None => Some(profile(&data.sources(), route, 200)),
        }
    }

    pub(crate) fn draw_live(&mut self, canvas: &mut Canvas, pos: (i32, i32), view: Geom, data: &MapInput) {
        self.cache = None;
        let live = self.live.get_or_insert_with(Live::default);
        live.poll();
        let lead = (self.travel_px * 2.0).max(view.filter_width * 6.0);
        let pad = MARGIN.max(lead.min(view.h as f64 / 3.0).ceil() as i32);
        let mut ready = false;
        let mut draw = None;
        let mut best = None;
        for (index, (key, stored)) in live.sheets.iter().enumerate() {
            if key.layer != self.layer || !key.geom.covers(view, 0) { continue; }
            let Some(sheet) = stored.get() else { continue };
            let current = data.current_sheet(key);
            let sharp = key.geom.filter_width <= view.filter_width;
            let enough = current && sharp && sheet.complete && key.geom.covers(view, pad / 2);
            ready |= enough;
            // Keep the finished map visible until its replacement has the fine terrain too.
            let rank = (sheet.complete, sharp, current, -key.geom.filter_width, enough);
            if best.is_none_or(|old| rank > old) {
                best = Some(rank);
                draw = Some((index, sheet));
            }
        }
        live.range = None;
        let shown = draw.as_ref().filter(|(_, s)| s.complete)
            .map_or(f64::INFINITY, |(index, _)| live.sheets[*index].0.geom.source_mpp());
        if let Some((index, sheet)) = draw {
            let key = &live.sheets[index].0;
            canvas.blit_packed(pos, (view.w, view.h), (key.geom.w, key.geom.h), key.geom.offset(view), &sheet.pixels);
            live.range = sheet.range;
            live.sheets[..=index].rotate_right(1);
        } else if let Some(ov) = &data.overview {
            let (geom, pixels) = live.backdrop.as_ref()
                .filter(|b| b.layer == self.layer && b.source.as_ptr() == Arc::as_ptr(ov) && b.geom.covers(view, 0))
                .and_then(|b| Some((b.geom, b.pixels.get()?)))
                .unwrap_or_else(|| {
                    let geom = view.grown(pad);
                    let src = data.sources();
                    let bytes = geom.w as usize * geom.h as usize * 4;
                    let _memory = reserve(Work::Frame, bytes * 2);
                    let pixels = preview(geom, self.layer, &src);
                    live.backdrop = Some(Backdrop { geom, layer: self.layer, source: Arc::downgrade(ov), pixels: Stored::new(&pixels, bytes) });
                    (geom, pixels)
                });
            canvas.blit_packed(pos, (view.w, view.h), (geom.w, geom.h), geom.offset(view), &pixels);
        }
        if shown > view.source_mpp() {
            let mut candidates: Vec<_> = live.sheets.iter()
                .filter(|(k, _)| k.layer == self.layer && k.geom.source_mpp() < shown).collect();
            let scale = |g: Geom| (g.ppd / view.ppd).max(view.ppd / g.ppd);
            candidates.sort_by(|(a, _), (b, _)| {
                let quality = |g: Geom| g.source_mpp().max(view.source_mpp());
                quality(a.geom).total_cmp(&quality(b.geom)).then_with(|| scale(a.geom).total_cmp(&scale(b.geom)))
            });
            for (key, stored) in candidates {
                let Some(sheet) = stored.get() else { continue };
                if sheet.overlap(key.geom, view, canvas, pos) {
                    live.range = sheet.range;
                    break;
                }
            }
        }
        if let Some(job) = &live.job {
            // On a slow machine a first detailed pass can take longer than the travel margin.
            // Finish it while its pixels can still seed the next strip.
            let rolling = self.travel_px > 0.0 && view.filter_width == 1.0 && self.layer != Layer::Elevation;
            let margin = if rolling { -view.w.min(view.h) / 2 } else { 0 };
            if job.key.layer != self.layer || !job.key.geom.covers(view, margin) || job.key.geom.filter_width > view.filter_width
                || !job.key.data.terrain.same_sources(data.terrain) || !data.same_maps(&job.key.data) {
                job.stop.store(true, Ordering::Relaxed);
            }
        } else if !ready {
            let stride = sampling(view);
            let mut geom = view.grown(pad);
            geom.w = (geom.w + stride - 1) / stride * stride;
            geom.h = (geom.h + stride - 1) / stride * stride;
            let mut scroll = None;
            if self.travel_px > 0.0 && view.filter_width == 1.0 && self.layer != Layer::Elevation {
                for (prev, sheet) in &live.sheets {
                    if prev.layer != self.layer || !data.current_sheet(prev) { continue; }
                    let Some(sheet) = sheet.get() else { continue };
                    if let Some((aligned, copy)) = Scroll::aligned(prev.geom, geom, sheet) {
                        geom = aligned;
                        scroll = Some(copy);
                        break;
                    }
                }
            }
            let key = Key { layer: self.layer, geom, data: data.key() };
            live.job = Some(Job::start(key, data.snapshot(), scroll));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{rgb, unpack};
    use std::time::{Duration, Instant};

    #[test]
    fn a_completed_map_survives_a_preview_and_travel_until_the_new_ground_is_complete() {
        let terrain = Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
        let data = MapInput { terrain: &terrain, overview: None, mid: None, models: Vec::new() };
        let mut map = MapState { travel_px: 25.0, ..Default::default() };
        let mut canvas = Canvas::new(192, 156);
        let view = Geom::local(0.0, 0.0, 0.03, 192, 156);
        let moving = Geom { lon_c: view.to_lonlat(120.0, 78.0).0, ..view };
        let key = |geom| Arc::new(Key { geom, layer: Layer::Colour, data: data.key() });
        let (first, next) = (key(view.grown(MARGIN)), key(moving.grown(50)));
        let pixels = |k: &Key, c, complete| {
            let n = k.geom.w as usize * k.geom.h as usize;
            Stored::new(&Arc::new(Sheet { pixels: vec![c; n], range: None, complete }), n * 4)
        };
        let (old, draft, fine) = (rgb(240, 24, 16), rgb(55, 55, 55), rgb(15, 110, 210));
        let (send, receive) = channel();
        let job = Job { key: next.clone(), stop: Arc::new(AtomicBool::new(false)), receive };
        let stored = pixels(&first, old, true);
        map.live = Some(Live { job: Some(job), sheets: vec![(first, stored)], ..Default::default() });
        send.send(pixels(&next, draft, false)).unwrap();
        map.draw_live(&mut canvas, (0, 0), moving, &data);
        assert!(canvas.px.iter().all(|&p| p == old));
        assert!(map.refining());
        send.send(pixels(&next, fine, true)).unwrap();
        drop(send);
        map.draw_live(&mut canvas, (0, 0), moving, &data);
        assert!(!map.refining());
        assert!(canvas.px.iter().all(|&p| p == fine));
        let wider = Geom { filter_width: 4.0, ..moving };
        map.draw_live(&mut canvas, (0, 0), wider, &data);
        assert!(canvas.px.iter().all(|&p| p == fine));
        assert!(!map.refining(), "a wider filter cannot invalidate sharper coverage");
        map.layer = Layer::IrDay;
        canvas.px.fill(0);
        map.draw_live(&mut canvas, (0, 0), moving, &data);
        assert!(!canvas.px.contains(&fine));
    }

    #[test]
    fn travelling_keeps_sharp_overlap_while_a_complete_coarser_map_covers_the_edges() {
        let terrain = Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
        let data = MapInput { terrain: &terrain, overview: None, mid: None, models: Vec::new() };
        let mut map = MapState { travel_px: 25.0, ..Default::default() };
        let mut canvas = Canvas::new(192, 156);
        let view = Geom::local(0.0, 0.0, 0.03, 192, 156);
        let moved = Geom { lon_c: view.to_lonlat(120.0, 78.0).0, ..view };
        let key = |geom| Arc::new(Key { geom, layer: Layer::Colour, data: data.key() });
        let (sharp, coarse, current) = (rgb(136, 74, 16), rgb(55, 55, 55), rgb(12, 150, 210));
        let (sender, receive) = channel();
        let wanted = key(moved.grown(64));
        let live = map.live.get_or_insert_with(Live::default);
        live.job = Some(Job { key: wanted.clone(), stop: Arc::new(AtomicBool::new(false)), receive });
        let sheet = |g: Geom, colour| {
            let n = g.w as usize * g.h as usize;
            Stored::new(&Arc::new(Sheet { pixels: vec![colour; n], range: None, complete: true }), n * 4)
        };
        let recent = Geom { filter_width: 4.0, ..moved.grown(64) };
        Live::install(&mut live.sheets, &key(view), sheet(view, sharp));
        Live::install(&mut live.sheets, &key(recent), sheet(recent, coarse));
        map.draw_live(&mut canvas, (0, 0), moved, &data);
        for row in canvas.px.chunks_exact(192) {
            assert!(row[..168].iter().all(|&p| p == sharp));
            assert!(row[168..].iter().all(|&p| p == coarse));
        }
        sender.send(sheet(wanted.geom, current)).unwrap();
        drop(sender);
        map.draw_live(&mut canvas, (0, 0), moved, &data);
        assert!(canvas.px.iter().all(|&p| p == current));
        assert!(!map.refining());
    }

    #[test]
    fn slow_travelling_maps_finish_while_their_pixels_still_help() {
        let terrain = Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
        let data = MapInput { terrain: &terrain, overview: None, mid: None, models: Vec::new() };
        let mut map = MapState { travel_px: 25.0, layer: Layer::IrDay, ..Default::default() };
        let mut canvas = Canvas::new(192, 156);
        let view = Geom::local(0.0, 0.0, 0.03, 192, 156);
        let geom = view.grown(50);
        let shifted = |pixels| Geom { lon_c: view.to_lonlat(96.0 + pixels, 78.0).0, ..view };
        for (next, travel, cancelled) in [(shifted(60.0), 25.0, false), (shifted(150.0), 25.0, true),
                (shifted(60.0), 0.0, true), (Geom { ppd: view.ppd * 2.0, ..view }, 25.0, true)] {
            map.travel_px = travel;
            let key = Arc::new(Key { geom, layer: map.layer, data: data.key() });
            let stop = Arc::new(AtomicBool::new(false));
            let (_send, receive) = channel();
            map.live = Some(Live { job: Some(Job { key, stop: stop.clone(), receive }), ..Default::default() });
            map.draw_live(&mut canvas, (0, 0), next, &data);
            assert_eq!(stop.load(Ordering::Relaxed), cancelled);
        }
    }

    #[test]
    fn cycling_through_presets_keeps_each_finished_scale_within_the_budget() {
        let terrain = Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
        let data = MapInput { terrain: &terrain, overview: None, mid: None, models: Vec::new() };
        let mut sheets = Vec::new();
        let mut install = |geom| {
            let key = Arc::new(Key { geom, layer: Layer::Colour, data: data.key() });
            let sheet = Arc::new(Sheet { pixels: vec![0; 144], range: None, complete: true });
            Live::install(&mut sheets, &key, Stored::new(&sheet, 4 * 144));
        };
        for extent in EXTENTS_KM {
            install(if extent == 0.0 { Geom::global(12, 12) } else { Geom::local(0.0, 0.0, extent, 12, 12) });
        }
        install(Geom::local(0.0, 0.0, 0.03, 12, 12));
        assert_eq!(sheets.len(), EXTENTS_KM.len() + 1);
    }

    #[test]
    fn cancelled_previews_and_travel_on_one_layer_do_not_flush_finished_layers() {
        let terrain = Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
        let data = MapInput { terrain: &terrain, overview: None, mid: None, models: Vec::new() };
        let mut sheets = Vec::new();
        let mut add = |layer, lon, complete| {
            let key = Arc::new(Key { geom: Geom::local(lon, 0.0, 0.03, 12, 12), layer, data: data.key() });
            let sheet = Arc::new(Sheet { pixels: vec![0; 144], range: None, complete });
            Live::install(&mut sheets, &key, Stored::new(&sheet, 4 * 144));
        };
        for layer in Layer::ALL { add(layer, 0.0, true); }
        for i in 1..25 {
            add(Layer::Colour, i as f64, true);
            add(Layer::IrDay, i as f64, false);
        }
        assert_eq!(sheets.len(), Layer::ALL.len() + 2);
        for layer in Layer::ALL {
            assert!(sheets.iter().any(|(key, sheet)| key.layer == layer && sheet.get().unwrap().complete));
        }
    }

    #[test]
    fn zoom_and_scroll_reuse_the_same_geographic_pixels_only_where_the_previous_map_reaches() {
        for first in [Geom::local(179.9999, 0.0, 0.12, 95, 61), Geom::polar(22.0, 5.0, 89.99, 0.12, 95, 61)] {
            let mut canvas = Canvas::new(101, 69);
            let pixels = (0..95 * 61).map(|k| rgb((k % 95) as u8 * 2, (k / 95) as u8 * 4, 117)).collect();
            let sheet = Sheet { pixels, range: None, complete: true };
            for zoom in [0.5, 0.96, 1.0, 1.25, 2.5] {
                canvas.px.fill(0);
                let (lon_c, lat_c) = first.to_lonlat(58.5, 32.5);
                let view = Geom { ppd: first.ppd * zoom, lon_c, lat_c, ..first };
                assert!(sheet.overlap(first, view, &mut canvas, (3, 4)));
                assert_eq!(canvas.px[0], 0);
                for y in 0..61 {
                    for x in 0..95 {
                        let p = canvas.px[(y + 4) * 101 + (x + 3)];
                        let (lon, lat) = view.to_lonlat(x as f64 + 0.5, y as f64 + 0.5);
                        let (u, v) = first.to_px(lon, lat);
                        if u < -0.01 || u > 95.01 || v < -0.01 || v > 61.01 {
                            assert_eq!(p, 0);
                        } else if (0.51..94.49).contains(&u) && (0.51..60.49).contains(&v) {
                            let [r, g, b] = unpack(p);
                            assert_eq!(b, 117);
                            assert!((r as f64 - 2.0 * (u - 0.5)).abs() < 0.55);
                            assert!((g as f64 - 4.0 * (v - 0.5)).abs() < 0.55);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn travel_draws_only_the_new_strips_on_the_original_pixel_grid() {
        let terrain = Terrain::from_fn(0.0, 0.0, |x, y| (0.25 * (x * 0.5).sin() + 0.8 * (y * 0.3).cos()) as f32);
        let src = Sources { terrain: &terrain, overview: None, mid: None, models: &[] };
        let view = Geom::local(0.0, 0.0, 0.02, 80, 64);
        let before = render_raster(Layer::Slope, view, &src);
        let pixels = before.rgb.chunks_exact(3).map(|p| rgb(p[0], p[1], p[2])).collect();
        let sheet = Arc::new(Sheet { pixels, range: None, complete: true });
        for (dx, dy) in [(-14, -5), (-6, 9), (8, -8), (18, 12)] {
            let (lon, lat) = view.to_lonlat(40.2 + dx as f64, 32.3 + dy as f64);
            let want = Geom::local(lon, lat, 0.02, 80, 64);
            let (aligned, scroll) = Scroll::aligned(view, want, sheet.clone()).unwrap();
            assert_eq!(scroll.offset, (dx, dy));
            let (after, mask) = base_rows(Layer::Slope, aligned, &src, &AtomicBool::new(false), Some(&scroll));
            assert!(mask.is_none());
            assert!(after.rgb == render_raster(Layer::Slope, aligned, &src).rgb);
        }
        for other in [Geom { filter_width: 2.0, ..view }, Geom { ppd: view.ppd * 2.0, ..view }, Geom { lon_c: 3.0, ..view }] {
            assert!(Scroll::aligned(view, other, sheet.clone()).is_none());
        }
    }

    #[test]
    fn fast_map_enlargement_preserves_the_edges_and_interpolates_in_both_axes() {
        let grid = [rgb(12, 72, 194), rgb(200, 72, 194), rgb(12, 208, 252), rgb(200, 208, 252)];
        let image = expand(&grid, 2, 2, 51, 35);
        assert_eq!([image[0], image[50], image[51 * 34], image[51 * 35 - 1]], grid);
        assert_eq!(unpack(image[17 * 51 + 25]), [106, 140, 223]);
        assert!(image.iter().all(|c| *c >> 24 == 255));
        assert_eq!(expand(&grid[0..1], 1, 1, 6, 9), vec![grid[0]; 54]);
    }

    #[test]
    fn the_first_map_covers_the_view_before_decoding_and_then_shows_the_precise_ground_and_profile() {
        let terrain = Terrain::from_fn(0.0, 0.0, |x, y| (12.0 + x * 0.1 + y * 0.2) as f32);
        let count = crate::overview::NX * crate::overview::NY;
        let data = MapInput {
            terrain: &terrain, overview: Some(Arc::new(Overview::from_parts(vec![200; count], Some(vec![122; count * 3]), None, None))),
            mid: None, models: Vec::new(),
        };
        let mut map = MapState::default();
        let mut canvas = Canvas::new(96, 64);
        let view = Geom::local(0.0, 0.0, 0.04, 96, 64);
        map.draw_live(&mut canvas, (0, 0), view, &data);
        assert!(map.refining() && map.live.as_ref().unwrap().backdrop.is_some());
        let first = canvas.px.clone();
        assert_ne!(unpack(first[0]), [0; 3]);
        let stop = Instant::now() + Duration::from_secs(30);
        let point = (0.00006, 0.00002);
        let route = [(0.0, 0.0), point, (-0.0002, 0.0)];
        assert!(map.read_at(&data, (0.1, 0.2)).is_none());
        assert!(map.route(&data, &route[..2]).is_none());
        loop {
            map.draw_live(&mut canvas, (0, 0), view, &data);
            if let (false, Some((z, slope)), Some(points)) = (map.refining(), map.read_at(&data, point), map.route(&data, &route)) {
                let src = data.sources();
                assert_eq!(z, src.elevation(point.0, point.1));
                assert_eq!(slope, src.slope(point.0, point.1));
                let exact = profile(&src, &route, 200);
                assert_eq!(points.len(), 200);
                assert!(points.iter().zip(exact).all(|(p, q)| p.h == q.h && p.slope_deg == q.slope_deg));
                break;
            }
            assert!(Instant::now() < stop);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(first != canvas.px);
        let complete = map.completed_rgb().unwrap();
        assert!(complete == render_raster(map.layer, view.grown(MARGIN), &data.sources()).rgb);
        map.leave();
        assert!(map.read_at(&data, point).is_none());
    }
}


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
        key.terrain.matches(self.terrain)
            && key.overview.as_ref().map(Weak::as_ptr) == self.overview.as_ref().map(Arc::as_ptr)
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

fn interpolate(a: Color, b: Color, t: u32) -> Color {
    let pair = |x: u32, y: u32| (((x & 0xff00ff) * (256 - t) + (y & 0xff00ff) * t + 0x800080) >> 8) & 0xff00ff;
    pair(a, b) | (pair(a >> 8, b >> 8) << 8)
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
    fn start(key: Key, inputs: Inputs) -> Self {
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
                let (mut base, mask) = base_rows(layer, grid, &src, &stop);
                if !send_sheet(&base, mask.is_none()) { return; }
                let Some(mask) = mask else { return };
                let _pixels = reserve(Work::Frame, count * (36 + inputs.models.len()));
                for (g, remote, mine) in models_of(&src, &mask) {
                    let rover = remote.then_some(inputs.terrain.gen.world);
                    let Some(px) = gen_pixels(&g, rover, layer, &grid, base.range, &mine, &stop) else { return };
                    base.put(&px);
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

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        loop {
            match job.receive.try_recv() {
                Ok(sheet) => {
                    if job.stop.load(Ordering::Relaxed) { continue; }
                    self.sheets.retain(|(key, prev)| !Arc::ptr_eq(key, &job.key) && prev.present());
                    self.sheets.insert(0, (job.key.clone(), sheet));
                    self.sheets.truncate(4);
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
        let current = |key: &Key| key.geom.filter_width == view.filter_width && data.current(&key.data);
        let pad = MARGIN.max((view.filter_width * 6.0).min(view.h as f64 / 3.0) as i32);
        let mut ready = false;
        let mut draw = None;
        for (index, (key, stored)) in live.sheets.iter().enumerate() {
            if key.layer != self.layer || !key.geom.covers(view, 0) { continue; }
            let valid = current(key);
            if !valid && draw.is_some() { continue; }
            let Some(sheet) = stored.get() else { continue };
            ready = valid && sheet.complete && key.geom.covers(view, pad / 2);
            draw = Some((index, sheet));
            if valid { break; }
        }
        live.range = None;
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
        if let Some(job) = &live.job {
            if job.key.layer != self.layer || !job.key.geom.covers(view, 0) || !current(&job.key) {
                job.stop.store(true, Ordering::Relaxed);
            }
        } else if !ready {
            let stride = sampling(view);
            let mut geom = view.grown(pad);
            geom.w = (geom.w + stride - 1) / stride * stride;
            geom.h = (geom.h + stride - 1) / stride * stride;
            let key = Key { layer: self.layer, geom, data: data.key() };
            live.job = Some(Job::start(key, data.snapshot()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{rgb, unpack};
    use std::time::{Duration, Instant};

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


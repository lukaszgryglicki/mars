//! Fixed-function OpenGL 1.x presentation: the picture of the canvas (800x600, or as many pixels as the window has for it:
//! `gfx::Canvas::set_scale`) is uploaded into one power-of-two RGBA texture, as large as it needs and the driver allows,
//! and drawn as a textured quad (letterboxed to keep 4:3). No shaders, no extensions: only functions that exist in every
//! OpenGL since 1.1, loaded by name through SDL so no GL library has to be linked.

use std::ffi::c_void;

const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_WRAP_S: u32 = 0x2802;
const GL_TEXTURE_WRAP_T: u32 = 0x2803;
const GL_LINEAR: i32 = 0x2601;
const GL_CLAMP: i32 = 0x2900;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_QUADS: u32 = 0x0007;
const GL_PROJECTION: u32 = 0x1701;
const GL_MODELVIEW: u32 = 0x1700;
const GL_UNPACK_ALIGNMENT: u32 = 0x0CF5;
const GL_DEPTH_TEST: u32 = 0x0B71;
const GL_LIGHTING: u32 = 0x0B50;
const GL_BLEND: u32 = 0x0BE2;
const GL_NO_ERROR: u32 = 0;
const GL_MAX_TEXTURE_SIZE: u32 = 0x0D33;

/// The side of the texture at first (enough for the 800x600 canvas).
const TEX: usize = 1024;
/// The largest side of the texture that a picture may need, whatever the driver allows.
const TEX_MAX: usize = 4096;

type FnClearColor = extern "system" fn(f32, f32, f32, f32);
type FnClear = extern "system" fn(u32);
type FnViewport = extern "system" fn(i32, i32, i32, i32);
type FnMatrixMode = extern "system" fn(u32);
type FnLoadIdentity = extern "system" fn();
type FnOrtho = extern "system" fn(f64, f64, f64, f64, f64, f64);
type FnEnable = extern "system" fn(u32);
type FnGenTextures = extern "system" fn(i32, *mut u32);
type FnBindTexture = extern "system" fn(u32, u32);
type FnTexParameteri = extern "system" fn(u32, u32, i32);
type FnTexImage2D = extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
type FnTexSubImage2D = extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
type FnPixelStorei = extern "system" fn(u32, i32);
type FnBegin = extern "system" fn(u32);
type FnEnd = extern "system" fn();
type FnTexCoord2f = extern "system" fn(f32, f32);
type FnVertex2f = extern "system" fn(f32, f32);
type FnColor3f = extern "system" fn(f32, f32, f32);
type FnGetError = extern "system" fn() -> u32;
type FnGetIntegerv = extern "system" fn(u32, *mut i32);

pub struct Gl {
    tex: u32,
    /// The side of the texture now, and the largest that the driver allows (at most `TEX_MAX`).
    tex_side: std::cell::Cell<usize>,
    max_side: usize,
    tex_image: FnTexImage2D,
    clear_color: FnClearColor,
    clear: FnClear,
    viewport: FnViewport,
    matrix_mode: FnMatrixMode,
    load_identity: FnLoadIdentity,
    ortho: FnOrtho,
    enable: FnEnable,
    disable: FnEnable,
    bind_texture: FnBindTexture,
    tex_sub_image: FnTexSubImage2D,
    begin: FnBegin,
    end: FnEnd,
    tex_coord: FnTexCoord2f,
    vertex: FnVertex2f,
    color: FnColor3f,
    get_error: FnGetError,
}

macro_rules! load {
    ($loader:expr, $name:literal, $ty:ty) => {{
        let p = $loader($name);
        if p.is_null() {
            return Err(format!("OpenGL function {} is missing", $name));
        }
        // SAFETY: the pointer comes from the driver for exactly this function name and signature.
        unsafe { std::mem::transmute::<*const c_void, $ty>(p) }
    }};
}

impl Gl {
    /// Loads the handful of GL 1.1 functions through `loader` (SDL's `gl_get_proc_address`) and creates the texture.
    /// A GL context must be current.
    pub fn load(loader: &dyn Fn(&str) -> *const c_void) -> Result<Gl, String> {
        let gen_textures = load!(loader, "glGenTextures", FnGenTextures);
        let tex_parameteri = load!(loader, "glTexParameteri", FnTexParameteri);
        let tex_image = load!(loader, "glTexImage2D", FnTexImage2D);
        let pixel_storei = load!(loader, "glPixelStorei", FnPixelStorei);
        let bind_texture = load!(loader, "glBindTexture", FnBindTexture);
        let get_integerv = load!(loader, "glGetIntegerv", FnGetIntegerv);
        let mut max = 0i32;
        get_integerv(GL_MAX_TEXTURE_SIZE, &mut max);
        let gl = Gl {
            tex: 0,
            tex_side: std::cell::Cell::new(TEX),
            max_side: (max.max(TEX as i32) as usize).min(TEX_MAX),
            tex_image,
            clear_color: load!(loader, "glClearColor", FnClearColor),
            clear: load!(loader, "glClear", FnClear),
            viewport: load!(loader, "glViewport", FnViewport),
            matrix_mode: load!(loader, "glMatrixMode", FnMatrixMode),
            load_identity: load!(loader, "glLoadIdentity", FnLoadIdentity),
            ortho: load!(loader, "glOrtho", FnOrtho),
            enable: load!(loader, "glEnable", FnEnable),
            disable: load!(loader, "glDisable", FnEnable),
            bind_texture,
            tex_sub_image: load!(loader, "glTexSubImage2D", FnTexSubImage2D),
            begin: load!(loader, "glBegin", FnBegin),
            end: load!(loader, "glEnd", FnEnd),
            tex_coord: load!(loader, "glTexCoord2f", FnTexCoord2f),
            vertex: load!(loader, "glVertex2f", FnVertex2f),
            color: load!(loader, "glColor3f", FnColor3f),
            get_error: load!(loader, "glGetError", FnGetError),
        };
        let mut tex = 0u32;
        gen_textures(1, &mut tex);
        bind_texture(GL_TEXTURE_2D, tex);
        tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        // clamping to the edge texel (OpenGL 1.2) keeps the picture's first row and column from blending with the black
        // border when it is magnified; a 1.1 driver does not know it and gets the old clamp
        let _ = (gl.get_error)();
        tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        if (gl.get_error)() != GL_NO_ERROR {
            tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP);
            tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP);
        }
        pixel_storei(GL_UNPACK_ALIGNMENT, 1);
        let blank = vec![0u8; TEX * TEX * 4];
        tex_image(GL_TEXTURE_2D, 0, GL_RGBA as i32, TEX as i32, TEX as i32, 0, GL_RGBA, GL_UNSIGNED_BYTE, blank.as_ptr() as *const c_void);
        let err = (gl.get_error)();
        if err != GL_NO_ERROR {
            return Err(format!("OpenGL error 0x{:x} while creating the texture", err));
        }
        Ok(Gl { tex, ..gl })
    }

    pub fn view_scale(w: usize, h: usize, win_w: i32, win_h: i32, max_side: usize) -> f32 {
        let Some((_, _, vw, _)) = Self::letterbox(w, h, win_w, win_h) else { return 1.0 };
        (vw as f32 / w as f32).min(max_side as f32 / w.max(h) as f32)
    }

    /// The largest side of a picture that `present` can show.
    pub fn max_side(&self) -> usize {
        self.max_side
    }

    /// Draws an RGBA picture (4 bytes per pixel, at most `max_side` on a side) scaled into the window, keeping the aspect
    /// ratio. The texture grows to the next power of two that holds the picture.
    pub fn present(&self, rgba: &[u8], w: usize, h: usize, win_w: i32, win_h: i32) {
        self.present_rows(rgba, w, h, win_w, win_h, &[]);
    }

    pub(crate) fn present_rows(&self, rgba: &[u8], w: usize, h: usize, win_w: i32, win_h: i32, rows: &[std::ops::Range<usize>]) {
        if w == 0 || h == 0 || w > self.max_side || h > self.max_side || rgba.len() < w * h * 4 || win_w <= 0 || win_h <= 0 {
            return;
        }
        let tex = self.tex_side.get();
        let grow = w > tex || h > tex;
        if grow {
            let side = w.max(h).next_power_of_two().min(self.max_side);
            (self.bind_texture)(GL_TEXTURE_2D, self.tex);
            (self.tex_image)(GL_TEXTURE_2D, 0, GL_RGBA as i32, side as i32, side as i32, 0, GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null());
            if (self.get_error)() != GL_NO_ERROR {
                return;
            }
            self.tex_side.set(side);
        }
        let tex = self.tex_side.get();
        let Some((vx, top, vw, vh)) = Self::letterbox(w, h, win_w, win_h) else { return };
        let vy = win_h - top - vh;
        (self.clear_color)(0.0, 0.0, 0.0, 1.0);
        (self.clear)(GL_COLOR_BUFFER_BIT);
        (self.viewport)(vx, vy, vw, vh);
        (self.matrix_mode)(GL_PROJECTION);
        (self.load_identity)();
        (self.ortho)(0.0, 1.0, 1.0, 0.0, -1.0, 1.0);
        (self.matrix_mode)(GL_MODELVIEW);
        (self.load_identity)();
        (self.disable)(GL_DEPTH_TEST);
        (self.disable)(GL_LIGHTING);
        (self.disable)(GL_BLEND);
        (self.enable)(GL_TEXTURE_2D);
        (self.bind_texture)(GL_TEXTURE_2D, self.tex);
        let update = |src: std::ops::Range<usize>| {
            let bytes = &rgba[src.start * w * 4..src.end * w * 4];
            (self.tex_sub_image)(GL_TEXTURE_2D, 0, 0, src.start as i32, w as i32, src.len() as i32, GL_RGBA, GL_UNSIGNED_BYTE, bytes.as_ptr() as *const c_void);
        };
        let full = grow || rows.is_empty();
        if full {
            update(0..h);
        } else {
            for span in rows { update(span.clone()); }
        }
        // the texels beyond the picture repeat its last column and row, so that magnifying never blends its edge with black
        if w < tex {
            let col: Vec<u8> = (0..h).flat_map(|y| rgba[(y * w + w - 1) * 4..(y * w + w) * 4].iter().copied()).collect();
            (self.tex_sub_image)(GL_TEXTURE_2D, 0, w as i32, 0, 1, h as i32, GL_RGBA, GL_UNSIGNED_BYTE, col.as_ptr() as *const c_void);
        }
        if h < tex && (full || rows.iter().any(|r| r.end == h)) {
            let last = &rgba[(h - 1) * w * 4..h * w * 4];
            let mut row = last.to_vec();
            row.extend_from_slice(&last[(w - 1) * 4..w * 4]);
            (self.tex_sub_image)(GL_TEXTURE_2D, 0, 0, h as i32, (w + 1).min(tex) as i32, 1, GL_RGBA, GL_UNSIGNED_BYTE, row.as_ptr() as *const c_void);
        }
        let (u, v) = (w as f32 / tex as f32, h as f32 / tex as f32);
        (self.color)(1.0, 1.0, 1.0);
        (self.begin)(GL_QUADS);
        (self.tex_coord)(0.0, 0.0);
        (self.vertex)(0.0, 0.0);
        (self.tex_coord)(u, 0.0);
        (self.vertex)(1.0, 0.0);
        (self.tex_coord)(u, v);
        (self.vertex)(1.0, 1.0);
        (self.tex_coord)(0.0, v);
        (self.vertex)(0.0, 1.0);
        (self.end)();
    }

    /// Where a `w` x `h` picture lies in the window when it is scaled to fit and centred: x, y (counted from the top),
    /// width and height. `None` for an empty picture or window. With an odd difference the bar above the picture is the
    /// taller one: GL counts the bar below it from the bottom.
    pub fn letterbox(w: usize, h: usize, win_w: i32, win_h: i32) -> Option<(i32, i32, i32, i32)> {
        if w == 0 || h == 0 || win_w <= 0 || win_h <= 0 {
            return None;
        }
        let limit = crate::prefs::MAX_SIZE;
        let (aw, ah) = (win_w.min(limit.0 as i32), win_h.min(limit.1 as i32));
        let (vw, vh) = if w * 3 == h * 4 && aw >= 4 && ah >= 3 {
            let unit = (aw / 4).min(ah / 3);
            (unit * 4, unit * 3)
        } else {
            let aspect = w as f32 / h as f32;
            (aw.min((ah as f32 * aspect) as i32).max(1), ah.min((aw as f32 / aspect) as i32).max(1))
        };
        Some(((win_w - vw) / 2, win_h - vh - (win_h - vh) / 2, vw, vh))
    }

    /// Window pixel to picture position (for the mouse), also for the black bars around the picture: a drag may leave
    /// it. `None` for an empty picture or window.
    pub fn window_to_picture_f(w: usize, h: usize, win_w: i32, win_h: i32, x: i32, y: i32) -> Option<(f32, f32)> {
        let (vx, vy, vw, vh) = Self::letterbox(w, h, win_w, win_h)?;
        Some(((x - vx) as f32 * w as f32 / vw.max(1) as f32, (y - vy) as f32 * h as f32 / vh.max(1) as f32))
    }

    /// Window pixel to the picture pixel under the mouse, the black bars included, rounded down (the row right above
    /// the picture is -1). An empty picture or window leaves the position as it is.
    pub fn window_to_picture_i(w: usize, h: usize, win_w: i32, win_h: i32, x: i32, y: i32) -> (i32, i32) {
        Self::window_to_picture_f(w, h, win_w, win_h, x, y).map_or((x, y), |(px, py)| (px.floor() as i32, py.floor() as i32))
    }

    /// Window pixel to picture pixel (for the mouse); `None` outside the letterboxed picture.
    pub fn window_to_picture(w: usize, h: usize, win_w: i32, win_h: i32, x: i32, y: i32) -> Option<(i32, i32)> {
        let (px, py) = Self::window_to_picture_f(w, h, win_w, win_h, x, y)?;
        if px < 0.0 || py < 0.0 || px >= w as f32 || py >= h as f32 {
            None
        } else {
            Some((px as i32, py as i32))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_letterbox_is_exactly_what_the_mouse_maps_into_the_picture() {
        for (win_w, win_h) in [(800, 600), (400, 300), (1920, 1080), (1000, 1001), (1366, 768), (801, 600), (300, 900)] {
            let (x, y, w, h) = Gl::letterbox(800, 600, win_w, win_h).unwrap();
            assert!(x >= 0 && y >= 0 && x + w <= win_w && y + h <= win_h && (w == win_w || h == win_h), "{}x{}: {:?}", win_w, win_h, (x, y, w, h));
            let inside = |px: i32, py: i32| Gl::window_to_picture(800, 600, win_w, win_h, px, py).is_some();
            assert!(inside(x, y) && inside(x + w - 1, y + h - 1), "{}x{}: the corners of the box are the picture", win_w, win_h);
            assert!(!inside(x - 1, y) && !inside(x, y - 1) && !inside(x + w, y) && !inside(x, y + h), "{}x{}: just outside is a bar", win_w, win_h);
        }
        assert_eq!(Gl::letterbox(800, 600, 1920, 1080), Some((240, 0, 1440, 1080)), "a wide screen gets bars left and right");
        assert_eq!(Gl::letterbox(800, 600, 800, 600), Some((0, 0, 800, 600)));
        assert_eq!(Gl::letterbox(800, 600, 2880, 1800), Some((416, 132, 2048, 1536)));
        assert_eq!(Gl::letterbox(2048, 1536, 2880, 1800), Gl::letterbox(800, 600, 2880, 1800));
        assert_eq!(Gl::window_to_picture(800, 600, 2880, 1800, 416, 132), Some((0, 0)));
        assert_eq!(Gl::window_to_picture(800, 600, 2880, 1800, 2463, 1667), Some((799, 599)));
        assert_eq!(Gl::window_to_picture(800, 600, 2880, 1800, 2464, 1667), None);
        assert_eq!(Gl::letterbox(0, 600, 800, 600), None);
        assert_eq!(Gl::letterbox(800, 600, 0, 600), None);
    }

    #[test]
    fn the_canvas_has_the_pixels_of_the_window() {
        let s = |w: i32, h: i32, max: usize| Gl::view_scale(800, 600, w, h, max);
        assert_eq!((s(2048, 1536, 4096), s(1600, 1200, 4096), s(1024, 768, 4096), s(800, 600, 4096)), (2.56, 2.0, 1.28, 1.0));
        assert!((s(1920, 1080, 4096) - 1.8).abs() < 1e-6);
        assert_eq!((s(400, 300, 4096), s(0, 0, 4096)), (0.5, 1.0));
        assert_eq!((s(2048, 1536, 2048), s(2048, 1536, 1024), s(4000, 3000, 4096), s(8000, 6000, 4096)), (2.56, 1.28, 2.56, 2.56));
    }

    #[test]
    fn mouse_positions_map_through_the_letterbox() {
        // an 800x600 picture in a wide 1600x900 window: 1200x900 centred
        assert_eq!(Gl::window_to_picture(800, 600, 1600, 900, 800, 450), Some((400, 300)));
        assert_eq!(Gl::window_to_picture(800, 600, 1600, 900, 100, 450), None, "the black bar");
        assert_eq!(Gl::window_to_picture(800, 600, 1600, 900, 200, 0), Some((0, 0)));
        // a tall window: bars above and below
        assert_eq!(Gl::window_to_picture(800, 600, 800, 800, 400, 400), Some((400, 300)));
        assert_eq!(Gl::window_to_picture(800, 600, 800, 800, 400, 50), None);
        assert_eq!(Gl::window_to_picture(0, 600, 800, 800, 1, 1), None);
        // an odd difference puts the extra row of the bars above the picture (GL counts the lower bar from the bottom)
        assert_eq!(Gl::window_to_picture(800, 600, 1000, 1001, 500, 125), None);
        assert_eq!(Gl::window_to_picture(800, 600, 1000, 1001, 500, 126), Some((400, 0)));
        assert_eq!(Gl::window_to_picture(800, 600, 1000, 1001, 500, 875), Some((400, 599)));
        assert_eq!(Gl::window_to_picture(800, 600, 1000, 1001, 500, 876), None);
    }

    #[test]
    fn a_drag_can_leave_the_picture_and_keeps_its_scale() {
        // the bars give positions beyond the picture, in the same scale and with the same rows as inside it
        let close = |p: Option<(f32, f32)>, want: (f32, f32)| p.is_some_and(|(x, y)| (x - want.0).abs() < 0.01 && (y - want.1).abs() < 0.01);
        assert!(close(Gl::window_to_picture_f(800, 600, 1600, 900, 100, 450), (-200.0 / 3.0, 300.0)));
        assert!(close(Gl::window_to_picture_f(800, 600, 1600, 900, 1500, 0), (1300.0 * 2.0 / 3.0, 0.0)));
        // the row of the bar right above the picture is row -1, not row 0 (cutting the fraction would say 0)
        let (_, y) = Gl::window_to_picture_f(800, 600, 1000, 1001, 500, 125).unwrap();
        assert!(y < 0.0 && y.floor() as i32 == -1 && y as i32 == 0, "{}", y);
        assert!(close(Gl::window_to_picture_f(800, 600, 1000, 1001, 500, 126), (400.0, 0.0)));
        assert_eq!(Gl::window_to_picture_f(0, 600, 800, 800, 1, 1), None);
    }

    #[test]
    fn the_mouse_rows_of_the_bars_are_rounded_down_not_towards_zero() {
        // the bar row right above the picture is row -1: cutting the fraction would call it row 0, a row of the picture
        assert_eq!(Gl::window_to_picture_i(800, 600, 1000, 1001, 500, 125), (400, -1));
        assert_eq!(Gl::window_to_picture_i(800, 600, 1000, 1001, 500, 126), (400, 0));
        assert_eq!(Gl::window_to_picture_i(800, 600, 1000, 1001, 500, 875), (400, 599));
        assert_eq!(Gl::window_to_picture_i(800, 600, 1000, 1001, 500, 876), (400, 600));
        // the bar left of the picture: -66.67 is column -67
        assert_eq!(Gl::window_to_picture_i(800, 600, 1600, 900, 100, 450), (-67, 300));
        // nothing to map through: the position stays as it is
        assert_eq!(Gl::window_to_picture_i(0, 600, 800, 800, 1, 1), (1, 1));
    }
}

//! The SDL window, OpenGL (or software) presentation, input translation and the frame loop.

use crate::app::App;
use crate::audio;
use crate::gfx::{H, W};
use crate::gl::Gl;
use crate::prefs::WINDOW_SIZES;
use crate::ui::{Ev, Key, Mods};
use sdl2::event::Event;
use sdl2::keyboard::{Keycode, Mod};
use sdl2::mouse::MouseButton;
use sdl2::pixels::PixelFormatEnum;
use sdl2::surface::Surface;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Command line choices of the `play` command.
#[derive(Default)]
pub struct Options {
    pub data: PathBuf,
    pub saves: PathBuf,
    pub level: Option<f32>,
    /// The climb ability of the rover in new games, degrees (4 .. 60); 14 without it.
    pub max_slope: Option<f64>,
    /// How high the camera mast is raised at the start of new games, metres (0 .. 150); 0 without it.
    pub mast: Option<f64>,
    /// Radio level of new games, 0 .. 2 (1 without it): what the new game form starts with.
    pub radio: Option<f32>,
    /// The settings can change the random level of the game, the radio level and the max slope of the rover while it runs.
    /// Fixed for the run.
    pub allow_params_edit: bool,
    pub seed: Option<String>,
    pub lon: Option<String>,
    pub lat: Option<String>,
    pub date: Option<String>,
    /// Skip the menu and start a game with the form's values.
    pub new_game: bool,
    /// Leave after this many frames (tests and demos).
    pub frames: Option<u64>,
    pub screenshot: Option<PathBuf>,
    pub fullscreen: bool,
    /// Do not use OpenGL: copy the picture to the window surface.
    pub software: bool,
    /// Never open the sound system.
    pub no_sound: bool,
    /// Window size: an index into `prefs::WINDOW_SIZES` (remembered like the choice in the settings).
    pub size: Option<u8>,
    /// Camera picture size, 0 auto, 1 low, 2 medium, 3 high (remembered like the choice in the settings).
    pub quality: Option<u8>,
    /// Minutes of play between two autosaves in the background (`App::set_autosave_minutes`; none without it).
    pub autosave: Option<u32>,
}

/// The modifier keys of an SDL key state.
fn mods_of(keymod: Mod) -> Mods {
    Mods { shift: keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD), ctrl: keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD), alt: keymod.intersects(Mod::LALTMOD | Mod::RALTMOD) }
}

pub fn translate_key(code: Keycode, keymod: Mod) -> Option<(Key, Mods)> {
    let mods = mods_of(keymod);
    let key = match code {
        Keycode::UP => Key::Up,
        Keycode::DOWN => Key::Down,
        Keycode::LEFT => Key::Left,
        Keycode::RIGHT => Key::Right,
        Keycode::PAGEUP => Key::PageUp,
        Keycode::PAGEDOWN => Key::PageDown,
        Keycode::HOME => Key::Home,
        Keycode::END => Key::End,
        Keycode::RETURN | Keycode::KP_ENTER => Key::Enter,
        Keycode::ESCAPE => Key::Escape,
        Keycode::TAB => Key::Tab,
        Keycode::BACKSPACE => Key::Backspace,
        Keycode::DELETE => Key::Delete,
        Keycode::SPACE => Key::Space,
        Keycode::KP_PLUS => Key::Char('+'),
        Keycode::KP_MINUS => Key::Char('-'),
        Keycode::KP_0 => Key::Char('0'),
        Keycode::KP_1 => Key::Char('1'),
        Keycode::KP_2 => Key::Char('2'),
        Keycode::KP_3 => Key::Char('3'),
        Keycode::KP_4 => Key::Char('4'),
        Keycode::KP_5 => Key::Char('5'),
        Keycode::KP_6 => Key::Char('6'),
        Keycode::KP_7 => Key::Char('7'),
        Keycode::KP_8 => Key::Char('8'),
        Keycode::KP_9 => Key::Char('9'),
        Keycode::F1 => Key::F(1),
        Keycode::F2 => Key::F(2),
        Keycode::F3 => Key::F(3),
        Keycode::F4 => Key::F(4),
        Keycode::F5 => Key::F(5),
        Keycode::F6 => Key::F(6),
        Keycode::F7 => Key::F(7),
        Keycode::F8 => Key::F(8),
        Keycode::F9 => Key::F(9),
        Keycode::F10 => Key::F(10),
        Keycode::F11 => Key::F(11),
        Keycode::F12 => Key::F(12),
        other => {
            let v = other.into_i32();
            if (33..127).contains(&v) {
                Key::Char((v as u8 as char).to_ascii_lowercase())
            } else {
                return None;
            }
        }
    };
    Some((key, mods))
}

fn button_number(b: MouseButton) -> Option<u8> {
    match b {
        MouseButton::Left => Some(1),
        MouseButton::Middle => Some(2),
        MouseButton::Right => Some(3),
        _ => None,
    }
}

enum Output {
    Gl { _ctx: sdl2::video::GLContext, gl: Gl },
    Surface,
}

fn open_window(video: &sdl2::VideoSubsystem, opts: &Options, size: (u32, u32)) -> Result<(sdl2::video::Window, Output), String> {
    if !opts.software {
        let attr = video.gl_attr();
        attr.set_double_buffer(true);
        attr.set_context_version(2, 1);
        let mut b = video.window("Mars Rover Operator", size.0, size.1);
        b.opengl().resizable().position_centered();
        if opts.fullscreen {
            b.fullscreen_desktop();
        }
        let attempt = b.build().map_err(|e| e.to_string()).and_then(|window| {
            let ctx = window.gl_create_context()?;
            window.gl_make_current(&ctx)?;
            let gl = Gl::load(&|name| video.gl_get_proc_address(name) as *const c_void)?;
            let _ = video.gl_set_swap_interval(sdl2::video::SwapInterval::VSync);
            Ok((window, Output::Gl { _ctx: ctx, gl }))
        });
        match attempt {
            Ok(r) => return Ok(r),
            Err(e) => eprintln!("OpenGL is not available ({}): using the software window instead", e),
        }
    }
    let mut b = video.window("Mars Rover Operator", size.0, size.1);
    b.position_centered().resizable();
    if opts.fullscreen {
        b.fullscreen_desktop();
    }
    let window = b.build().map_err(|e| format!("cannot open a window: {}", e))?;
    Ok((window, Output::Surface))
}

/// What the window must do to follow the settings `(full screen, window size index)`, given what it is now (the size is
/// the one last given to the window itself): switch full screen, and resize. A window that leaves full screen keeps the
/// size and place that SDL restores, unless another size was chosen meanwhile.
fn window_actions(had: (bool, u8), want: (bool, u8)) -> (Option<bool>, bool) {
    let switch = (want.0 != had.0).then_some(want.0);
    (switch, !switch.unwrap_or(had.0) && want.1 != had.1)
}

/// The sound device. With `--no-sound` the audio system is left alone altogether: it is not even initialised.
fn start_audio(sdl: &sdl2::Sdl, opts: &Options, params: &audio::Shared) -> Option<sdl2::audio::AudioDevice<audio::Device>> {
    if opts.no_sound {
        return None;
    }
    let subsystem = sdl.audio().ok()?;
    audio::open(&subsystem, params.clone())
}

pub fn play(opts: Options) -> Result<(), String> {
    crate::memcap::start_play();
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    let mut app = App::new(&opts.data, opts.saves.clone())?;
    app.run_then_shutdown(|app| run(&sdl, &video, app, &opts))
}

fn run(sdl: &sdl2::Sdl, video: &sdl2::VideoSubsystem, app: &mut App, opts: &Options) -> Result<(), String> {
    app.assets.geo.ctx.clean_work();
    if let Some(l) = opts.level {
        app.prefs.level = l.clamp(0.0, crate::chaos::MAX_LEVEL);
        let level = app.prefs.level;
        app.setup_form().level.set(&crate::prefs::level_text(level));
    }
    if let Some(s) = opts.max_slope {
        app.prefs.slope = s.clamp(crate::rover::SLOPE_MIN_DEG, crate::rover::SLOPE_MAX_DEG);
        let slope = app.prefs.slope;
        app.setup_form().slope.set(&crate::setup::slope_text(slope));
    }
    if let Some(m) = opts.mast {
        app.prefs.mast = m.clamp(0.0, crate::sim::MAST_MAX_M);
        let mast = app.prefs.mast;
        app.setup_form().mast.set(&crate::setup::mast_text(mast));
    }
    {
        let f = app.setup_form();
        if let Some(v) = &opts.lon {
            f.lon.set(v);
        }
        if let Some(v) = &opts.lat {
            f.lat.set(v);
        }
        if let Some(v) = &opts.date {
            f.date.set(v);
        }
        if let Some(v) = &opts.seed {
            f.seed.set(v);
        }
    }
    if let Some(s) = opts.size {
        app.prefs.size = s.min(WINDOW_SIZES.len() as u8 - 1);
    }
    if let Some(q) = opts.quality {
        app.prefs.quality = q.min(crate::game::RESOLUTIONS.len() as u8);
    }
    if let Some(r) = opts.radio {
        app.prefs.radio = crate::radio::clamp_level(r);
        let radio = app.prefs.radio;
        app.setup_form().radio.set(&crate::prefs::level_text(radio));
    }
    if let Some(m) = opts.autosave {
        app.set_autosave_minutes(m);
    }
    app.prefs.params_edit = opts.allow_params_edit;
    app.prefs.fullscreen = opts.fullscreen;
    let (mut window, mut output) = open_window(video, opts, app.prefs.window_size())?;
    let (min_w, min_h) = WINDOW_SIZES[0];
    let (max_w, max_h) = crate::prefs::MAX_SIZE;
    window.set_minimum_size(min_w, min_h).map_err(|e| e.to_string())?;
    window.set_maximum_size(max_w, max_h).map_err(|e| e.to_string())?;
    let _audio_device = start_audio(sdl, opts, &app.sound);
    if opts.no_sound {
        app.prefs.no_sound = true;
    } else if _audio_device.is_none() {
        eprintln!("no sound device: playing silently");
    }
    let mut pump = sdl.event_pump()?;
    let keyboard = sdl.keyboard();
    let text_input = video.text_input();
    // SDL starts with text input on: off it goes until a screen asks for text, or the key that opens the new-game form would
    // also type itself into its first field
    text_input.stop();
    let mut text_on = false;
    if opts.new_game {
        app.open_new_game_screen();
        app.start_new_game();
    }

    let mut last = Instant::now();
    let mut frames: u64 = 0;
    let mut window_state = (opts.fullscreen, app.prefs.size);
    let mut presented = Presented::default();
    'main: loop {
        let (win_w, win_h) = window.size();
        let to_picture = |x: i32, y: i32| Gl::window_to_picture_i(W, H, win_w as i32, win_h as i32, x, y);
        for ev in pump.poll_iter() {
            match ev {
                Event::Quit { .. } => app.handle(Ev::Quit),
                Event::KeyDown { keycode: Some(code), keymod, repeat, .. } => {
                    if let Some((k, m)) = translate_key(code, keymod) {
                        // a held key repeats only where that helps (moving, zooming, editing)
                        if !repeat || repeats_when_held(k) {
                            app.handle(Ev::Key(k, m));
                        }
                    }
                }
                Event::TextInput { text, .. } => app.handle(Ev::Text(text)),
                Event::MouseMotion { x, y, .. } => {
                    let (px, py) = to_picture(x, y);
                    app.handle(Ev::Move { x: px, y: py });
                }
                Event::MouseButtonDown { mouse_btn, x, y, .. } => {
                    if let Some(b) = button_number(mouse_btn) {
                        let (px, py) = to_picture(x, y);
                        // a click with Shift held is the coarse step of what it adjusts, with Ctrl the finest
                        app.handle(Ev::Mods(mods_of(keyboard.mod_state())));
                        app.handle(Ev::Click { x: px, y: py, button: b });
                    }
                }
                Event::MouseButtonUp { mouse_btn, x, y, .. } => {
                    if let Some(b) = button_number(mouse_btn) {
                        let (px, py) = to_picture(x, y);
                        app.handle(Ev::Release { x: px, y: py, button: b });
                    }
                }
                Event::MouseWheel { y: dy, mouse_x, mouse_y, .. } => {
                    let (px, py) = to_picture(mouse_x, mouse_y);
                    app.handle(Ev::Mods(mods_of(keyboard.mod_state())));
                    app.handle(Ev::Wheel { x: px, y: py, dy });
                }
                Event::Window { .. } => presented.window = None,
                _ => {}
            }
        }
        if app.quit {
            break 'main;
        }
        let want = (app.prefs.fullscreen, app.prefs.size);
        if want != window_state {
            presented.window = None;
            if let (Some(on), _) = window_actions(window_state, want) {
                match window.set_fullscreen(if on { sdl2::video::FullscreenType::Desktop } else { sdl2::video::FullscreenType::Off }) {
                    Ok(()) => window_state.0 = on,
                    // it did not happen: the settings must not say that it did
                    Err(_) => app.prefs.fullscreen = window_state.0,
                }
            }
            if window_actions(window_state, (window_state.0, want.1)).1 {
                let (w, h) = app.prefs.window_size();
                let _ = window.set_size(w, h);
                window.set_position(sdl2::video::WindowPos::Centered, sdl2::video::WindowPos::Centered);
                window_state.1 = want.1;
            }
        }
        let want_text = app.wants_text();
        if want_text != text_on {
            if want_text {
                text_input.start();
            } else {
                text_input.stop();
            }
            text_on = want_text;
        }
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f64().min(10.0);
        last = now;
        let ((win_w, win_h), max_side) = match &output {
            Output::Gl { gl, .. } => (window.drawable_size(), gl.max_side()),
            Output::Surface => (window.size(), crate::prefs::MAX_SIZE.0 as usize),
        };
        app.set_view_scale(Gl::view_scale(W, H, win_w as i32, win_h as i32, max_side));
        app.update(dt);
        if opts.screenshot.is_none() && opts.frames.is_none() {
            if let Some(g) = app.game_mut() { g.interactive_camera(); }
        }
        app.draw();
        let (pw, ph) = (app.canvas.pw, app.canvas.ph);
        let redraw = if app.game().is_some() {
            presented.changed(&app.canvas, (win_w, win_h))
        } else {
            presented = Presented::default();
            true
        };
        if redraw {
            match &mut output {
                Output::Gl { gl, .. } => {
                    gl.present_rows(app.canvas.bytes(), pw, ph, win_w as i32, win_h as i32, &presented.rows);
                    window.gl_swap_window();
                }
                Output::Surface => present_surface(&window, &pump, &mut app.canvas)?,
            }
        }
        frames += 1;
        if opts.frames.is_some_and(|n| frames >= n) {
            break 'main;
        }
        if let Some(wait) = FRAME_TIME.checked_sub(now.elapsed()) {
            std::thread::sleep(wait);
        }
    }
    if let Some(path) = &opts.screenshot {
        app.screenshot(path)?;
        println!("screenshot written to {}", path.display());
    }
    Ok(())
}

pub(crate) fn present_surface(window: &sdl2::video::Window, pump: &sdl2::EventPump, canvas: &mut crate::gfx::Canvas) -> Result<(), String> {
    let (pw, ph) = (canvas.pw as u32, canvas.ph as u32);
    let mut surf = Surface::from_data(canvas.bytes_mut(), pw, ph, pw * 4, PixelFormatEnum::ABGR8888)?;
    surf.set_blend_mode(sdl2::render::BlendMode::None)?;
    let mut ws = window.surface(pump)?;
    let (sw, sh) = ws.size();
    if let Some((x, y, w, h)) = Gl::letterbox(W, H, sw as i32, sh as i32) {
        let target = sdl2::rect::Rect::new(x, y, w as u32, h as u32);
        if (w as u32, h as u32) != (sw, sh) {
            ws.fill_rect(None, sdl2::pixels::Color::RGB(0, 0, 0))?;
        }
        if (w as u32, h as u32) == (pw, ph) {
            surf.blit(None, &mut ws, target)?;
        } else {
            surf.blit_scaled(None, &mut ws, target)?;
        }
    }
    ws.update_window()
}

#[derive(Default)]
struct Presented {
    rows: Vec<std::ops::Range<usize>>,
    window: Option<(u32, u32)>,
    image: Option<crate::gfx::Canvas>,
}

impl Presented {
    fn changed(&mut self, canvas: &crate::gfx::Canvas, window: (u32, u32)) -> bool {
        let (w, h) = (canvas.pw, canvas.ph);
        if self.image.as_ref().is_some_and(|last| (last.pw, last.ph) != (w, h)) {
            self.image = None;
            self.window = None;
        }
        let last = self.image.get_or_insert_with(|| crate::gfx::Canvas::new(w, h));
        self.rows.clear();
        let stride = w.max(1) * 32;
        let force = self.window != Some(window);
        for (i, (out, src)) in last.px.chunks_mut(stride).zip(canvas.px.chunks(stride)).enumerate() {
            if !force && out == src { continue; }
            out.copy_from_slice(src);
            let start = i * 32;
            let end = (start + 32).min(h);
            if let Some(span) = self.rows.last_mut().filter(|s| s.end == start) {
                span.end = end;
            } else {
                self.rows.push(start..end);
            }
        }
        self.window = Some(window);
        !self.rows.is_empty()
    }
}

pub(crate) const FRAME_TIME: Duration = Duration::from_nanos(1_000_000_000u64.div_ceil(60));

/// Keys that act again while they are held down.
fn repeats_when_held(k: Key) -> bool {
    matches!(k, Key::Up | Key::Down | Key::Left | Key::Right | Key::PageUp | Key::PageDown | Key::Home | Key::End | Key::Backspace | Key::Delete | Key::Char('+' | '-' | '=' | '_' | ',' | '.' | '[' | ']'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_identical_frames_in_an_unchanged_window_can_skip_the_upload() {
        let mut shown = Presented::default();
        let mut image = crate::gfx::Canvas::new(8, 6);
        let win = (800, 600);
        assert!(shown.changed(&image, win));
        assert!(!shown.changed(&image, win));
        image.px[47] ^= 1;
        assert!(shown.changed(&image, win));
        assert!(!shown.changed(&image, win));
        assert!(shown.changed(&image, (1024, 768)));
        assert!(shown.changed(&image, win));
        shown.window = None;
        assert!(shown.changed(&image, win));
        image.set_scale(1.5);
        assert!(shown.changed(&image, win));
        assert!(!shown.changed(&image, win));
    }

    #[test]
    fn only_changed_bands_of_a_visible_frame_need_an_upload() {
        let (w, h) = (47, 131);
        let win = (800, 600);
        let mut frame = crate::gfx::Canvas::new(w, h);
        let mut shown = Presented::default();
        assert!(shown.changed(&frame, win));
        assert_eq!(shown.rows.len(), 1);
        assert_eq!(shown.rows[0], 0..h);
        let mut texture = frame.px.clone();
        for y in [0, 32, 63, 130] { frame.px[(y + 1) * w - 1] = 0xff778899; }
        assert!(shown.changed(&frame, win));
        assert_eq!(shown.rows, [0..64, 128..131]);
        for span in &shown.rows {
            let at = span.start * w..span.end * w;
            texture[at.clone()].copy_from_slice(&frame.px[at]);
        }
        assert_eq!(texture, frame.px);
        assert!(!shown.changed(&frame, win));
        assert!(shown.rows.is_empty());
        shown.window = None;
        assert!(shown.changed(&frame, win));
        assert_eq!(shown.rows.len(), 1);
        assert_eq!(shown.rows[0], 0..h);
    }

    #[test]
    fn fast_frames_leave_time_for_the_display() {
        assert!(FRAME_TIME * 60 >= Duration::from_secs(1));
        assert!(FRAME_TIME * 59 < Duration::from_secs(1));
    }

    #[test]
    fn keys_translate_to_the_games_keys() {
        let none = Mod::empty();
        assert_eq!(translate_key(Keycode::UP, none), Some((Key::Up, Mods::NONE)));
        assert_eq!(translate_key(Keycode::KP_ENTER, none), Some((Key::Enter, Mods::NONE)));
        assert_eq!(translate_key(Keycode::F9, none), Some((Key::F(9), Mods::NONE)));
        assert_eq!(translate_key(Keycode::A, Mod::LSHIFTMOD), Some((Key::Char('a'), Mods::SHIFT)));
        assert_eq!(translate_key(Keycode::NUM_5, none), Some((Key::Char('5'), Mods::NONE)));
        assert_eq!(translate_key(Keycode::EQUALS, Mod::RSHIFTMOD), Some((Key::Char('='), Mods::SHIFT)));
        assert_eq!(translate_key(Keycode::KP_PLUS, none), Some((Key::Char('+'), Mods::NONE)));
        assert_eq!(translate_key(Keycode::LEFTBRACKET, none), Some((Key::Char('['), Mods::NONE)));
        // the volume keys, and their shifted forms (< and >) which arrive as the same keys with Shift
        assert_eq!(translate_key(Keycode::COMMA, none), Some((Key::Char(','), Mods::NONE)));
        assert_eq!(translate_key(Keycode::PERIOD, Mod::LSHIFTMOD), Some((Key::Char('.'), Mods::SHIFT)));
        assert_eq!(translate_key(Keycode::SLASH, none), Some((Key::Char('/'), Mods::NONE)));
        assert!(repeats_when_held(Key::Char(',')) && repeats_when_held(Key::Char('.')), "holding the key turns the volume on");
        assert!(!repeats_when_held(Key::Char('/')), "the mute is a switch");
        assert_eq!(translate_key(Keycode::LCTRL, none), None);
        assert!(translate_key(Keycode::S, Mod::LCTRLMOD).unwrap().1.ctrl);
    }

    #[test]
    fn the_window_follows_full_screen_and_size_changes() {
        // (switch full screen, resize) for (had) -> (want); the size is the one last given to the window itself
        assert_eq!(window_actions((false, 3), (false, 3)), (None, false), "nothing changed");
        assert_eq!(window_actions((false, 3), (false, 1)), (None, true), "a new size in a window");
        assert_eq!(window_actions((false, 3), (true, 3)), (Some(true), false), "full screen does not resize the window it leaves behind");
        assert_eq!(window_actions((true, 3), (true, 1)), (None, false), "a size chosen in full screen waits");
        assert_eq!(window_actions((true, 1), (false, 1)), (Some(false), false), "leaving full screen keeps what SDL restores (a manual resize, the place)");
        assert_eq!(window_actions((true, 3), (false, 0)), (Some(false), true), "but a size chosen meanwhile applies");
        // after a refused switch the window is still what it was: it is resized only if it is a window
        assert!(window_actions((false, 3), (false, 1)).1);
        assert!(!window_actions((true, 3), (true, 1)).1);
    }

    #[test]
    fn no_sound_leaves_the_audio_system_alone() {
        let sdl = sdl2::init().expect("SDL starts without a window");
        // a driver that needs no sound card, so that the control below works anywhere (even where the environment names another)
        assert!(sdl2::hint::set_with_priority("SDL_AUDIODRIVER", "dummy", &sdl2::hint::Hint::Override));
        let audio_on = || unsafe { sdl2::sys::SDL_WasInit(sdl2::sys::SDL_INIT_AUDIO) != 0 };
        let params = audio::shared();
        assert!(!audio_on());
        let device = start_audio(&sdl, &Options { no_sound: true, ..Default::default() }, &params);
        assert!(device.is_none() && !audio_on(), "--no-sound must not even initialise the audio system");
        let device = start_audio(&sdl, &Options::default(), &params);
        assert!(audio_on(), "without --no-sound the audio system starts");
        drop(device);
    }
}

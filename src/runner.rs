//! The SDL window, OpenGL (or software) presentation, input translation and the frame loop.

use crate::app::App;
use crate::audio;
use crate::gfx::{H, W};
use crate::gl::Gl;
use crate::ui::{Ev, Key, Mods};
use sdl2::event::{Event, WindowEvent};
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
}

pub fn translate_key(code: Keycode, keymod: Mod) -> Option<(Key, Mods)> {
    let mods = Mods { shift: keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD), ctrl: keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD), alt: keymod.intersects(Mod::LALTMOD | Mod::RALTMOD) };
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

fn open_window(video: &sdl2::VideoSubsystem, opts: &Options) -> Result<(sdl2::video::Window, Output), String> {
    if !opts.software {
        let attr = video.gl_attr();
        attr.set_double_buffer(true);
        attr.set_context_version(2, 1);
        let mut b = video.window("Mars Rover Operator", W as u32, H as u32);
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
    let mut b = video.window("Mars Rover Operator", W as u32, H as u32);
    b.position_centered().resizable();
    if opts.fullscreen {
        b.fullscreen_desktop();
    }
    let window = b.build().map_err(|e| format!("cannot open a window: {}", e))?;
    Ok((window, Output::Surface))
}

pub fn play(opts: Options) -> Result<(), String> {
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
    let (mut window, mut output) = open_window(video, opts)?;
    let audio_sub = sdl.audio().ok();
    let _audio_device = audio_sub.as_ref().and_then(|a| audio::open(a, app.sound.clone()));
    if _audio_device.is_none() {
        eprintln!("no sound device: playing silently");
    }
    let mut pump = sdl.event_pump()?;
    let text_input = video.text_input();
    let mut text_on = false;
    if opts.new_game {
        app.open_new_game_screen();
        app.start_new_game();
    }

    let mut last = Instant::now();
    let mut frames: u64 = 0;
    let mut fullscreen = opts.fullscreen;
    let mut surf = Surface::new(W as u32, H as u32, PixelFormatEnum::ABGR8888)?;
    'main: loop {
        let (win_w, win_h) = window.size();
        let to_picture = |x: i32, y: i32| -> (i32, i32) {
            match &output {
                Output::Gl { .. } => Gl::window_to_picture_i(W, H, win_w as i32, win_h as i32, x, y),
                Output::Surface => ((x as f64 * W as f64 / win_w.max(1) as f64).floor() as i32, (y as f64 * H as f64 / win_h.max(1) as f64).floor() as i32),
            }
        };
        for ev in pump.poll_iter() {
            match ev {
                Event::Quit { .. } => app.handle(Ev::Quit),
                Event::KeyDown { keycode: Some(code), keymod, repeat, .. } => {
                    if code == Keycode::F11 {
                        if !repeat {
                            fullscreen = !fullscreen;
                            let _ = window.set_fullscreen(if fullscreen { sdl2::video::FullscreenType::Desktop } else { sdl2::video::FullscreenType::Off });
                        }
                    } else if let Some((k, m)) = translate_key(code, keymod) {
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
                    app.handle(Ev::Wheel { x: px, y: py, dy });
                }
                Event::Window { win_event: WindowEvent::Exposed, .. } => {}
                _ => {}
            }
        }
        if app.quit {
            break 'main;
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
        app.update(dt);
        app.draw();
        match &mut output {
            Output::Gl { gl, .. } => {
                gl.present(app.canvas.bytes(), W, H, win_w as i32, win_h as i32);
                window.gl_swap_window();
            }
            Output::Surface => {
                surf.with_lock_mut(|px| px.copy_from_slice(app.canvas.bytes()));
                let mut ws = window.surface(&pump)?;
                surf.blit_scaled(None, &mut ws, None)?;
                ws.update_window()?;
            }
        }
        frames += 1;
        if opts.frames.is_some_and(|n| frames >= n) {
            break 'main;
        }
        // keep the loop near 60 frames a second when the driver does not wait for the display
        let spent = now.elapsed();
        if spent < Duration::from_millis(16) {
            std::thread::sleep(Duration::from_millis(16) - spent);
        }
    }
    if let Some(path) = &opts.screenshot {
        app.screenshot(path)?;
        println!("screenshot written to {}", path.display());
    }
    Ok(())
}

/// Keys that act again while they are held down.
fn repeats_when_held(k: Key) -> bool {
    matches!(k, Key::Up | Key::Down | Key::Left | Key::Right | Key::PageUp | Key::PageDown | Key::Home | Key::End | Key::Backspace | Key::Delete | Key::Char('+' | '-' | '=' | '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(translate_key(Keycode::LCTRL, none), None);
        assert!(translate_key(Keycode::S, Mod::LCTRLMOD).unwrap().1.ctrl);
    }
}

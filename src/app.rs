//! The whole program without SDL: screens, event routing, game flow (new, load, save, pause, loss, blackout) and drawing
//! into an 800x600 canvas. The runner feeds it events and shows the canvas; tests and screenshots drive it directly.

use crate::audio::{self, SoundParams};
use crate::charts::{charts, charts_key};
use crate::clock;
use crate::game::*;
use crate::gfx::*;
use crate::mappage::{self, map_key, map_move, map_press, map_release, map_wheel};
use crate::pages::*;
use crate::panels::*;
use crate::prefs::Prefs;
use crate::save::{self, SlotInfo, MAX_SLOT};
use crate::screens::{self, SaveMode, MenuItem, LIST_FIELD, LIST_PRESET, LIST_SLOT, PAUSE_ITEMS};
use crate::session::{self, Assets, Job, Loaded, Request};
use crate::setup::{self, Preview, Setup, F_DATE, F_LON, FIELDS};
use crate::ui::*;
use crate::util::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const AUTOSAVE_S: f64 = 300.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Menu,
    Setup,
    Loading,
    Game,
    Saves,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modal {
    None,
    Pause,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    None,
    Camera(i32, i32),
    Map,
}

pub struct App {
    pub assets: Arc<Assets>,
    pub prefs: Prefs,
    pub root: PathBuf,
    pub screen: Screen,
    pub canvas: Canvas,
    pub quit: bool,
    pub sound: audio::Shared,
    ui: Ui,
    modal: Modal,
    game: Option<Game>,
    setup: Setup,
    setup_back: Screen,
    date_auto: bool,
    preview: Option<(String, Option<Preview>, Option<(crate::ctx::TileId, bool)>)>,
    job: Option<Arc<Job>>,
    job_title: String,
    job_error: Option<String>,
    back: Screen,
    /// Where the loading screen returns to when it is cancelled or fails.
    job_back: Screen,
    menu_sel: usize,
    pause_sel: usize,
    save_mode: SaveMode,
    slots: Vec<SlotInfo>,
    slot_sel: usize,
    delete_armed: bool,
    armed_slot: u32,
    save_msg: String,
    /// Why "Save and quit" did not quit (shown under the pause menu).
    pause_msg: String,
    /// Where F12 puts screenshots (`$MARS_SHOTS`, else `./shots`).
    pub shots_dir: PathBuf,
    notice: Option<(String, f64)>,
    drag: Drag,
    user_pause: bool,
    lost_seen: bool,
    last_slot: Option<u32>,
    /// Slot of the saved game that is being loaded (becomes `last_slot` when it is installed).
    pending_slot: Option<u32>,
    autosave: bool,
    autosave_at: f64,
    t: f64,
    frame: u32,
}

impl App {
    pub fn new(data: &Path, root: PathBuf) -> Result<App, String> {
        let assets = Arc::new(Assets::open(data)?);
        Ok(App::with_assets(assets, root))
    }

    pub fn with_assets(assets: Arc<Assets>, root: PathBuf) -> App {
        let prefs = Prefs::load(&root);
        let now = clock::now_unix();
        let setup = Setup::new(prefs.level, now, Some(&*assets.astro));
        assets.start_overview();
        let slots = save::list_slots(&root);
        App {
            assets,
            prefs,
            root,
            screen: Screen::Menu,
            canvas: Canvas::new(W, H),
            quit: false,
            sound: audio::shared(),
            ui: Ui::default(),
            modal: Modal::None,
            game: None,
            setup,
            setup_back: Screen::Menu,
            date_auto: true,
            preview: None,
            job: None,
            job_title: String::new(),
            job_error: None,
            back: Screen::Menu,
            job_back: Screen::Menu,
            menu_sel: 0,
            pause_sel: 0,
            save_mode: SaveMode::Load,
            slots,
            slot_sel: 0,
            delete_armed: false,
            armed_slot: 0,
            save_msg: String::new(),
            pause_msg: String::new(),
            shots_dir: PathBuf::from(std::env::var("MARS_SHOTS").unwrap_or_else(|_| "shots".to_string())),
            notice: None,
            drag: Drag::None,
            user_pause: false,
            lost_seen: false,
            last_slot: None,
            pending_slot: None,
            autosave: true,
            autosave_at: 0.0,
            t: 0.0,
            frame: 0,
        }
    }

    /// The new-game form (the command line pre-fills it).
    pub fn setup_form(&mut self) -> &mut Setup {
        &mut self.setup
    }

    pub fn open_new_game_screen(&mut self) {
        self.open_setup(Screen::Menu);
    }

    /// Starts the game described by the form, as the Start button does.
    pub fn start_new_game(&mut self) {
        self.start_from_setup();
    }

    pub fn open_saves_screen(&mut self, mode: SaveMode, back: Screen) {
        self.open_saves(mode, back);
    }

    pub fn show_pause_menu(&mut self) {
        self.modal = Modal::Pause;
        self.pause_msg.clear();
    }

    /// Tools that only look at the game (screenshots, self test) must not write saved games.
    pub fn set_autosave(&mut self, on: bool) {
        self.autosave = on;
    }

    pub fn game(&self) -> Option<&Game> {
        self.game.as_ref()
    }

    pub fn game_mut(&mut self) -> Option<&mut Game> {
        self.game.as_mut()
    }

    /// Whether typed characters should arrive as text events (a text field has the focus).
    pub fn wants_text(&self) -> bool {
        self.screen == Screen::Setup
    }

    fn say(&mut self, text: &str) {
        match (self.screen, self.game.as_mut()) {
            (Screen::Game, Some(g)) => g.say(text),
            _ => self.notice = Some((text.to_string(), self.t + 4.0)),
        }
    }

    /// Puts a ready game on the console (used by the loader and by tools that load synchronously).
    pub fn install_game(&mut self, loaded: Loaded) {
        let mut g = Game::new(self.assets.clone(), loaded);
        g.page = Page::Camera;
        self.game = Some(g);
        self.screen = Screen::Game;
        self.modal = Modal::None;
        self.user_pause = false;
        self.lost_seen = false;
        self.autosave_at = 0.0;
        self.last_slot = self.pending_slot.take();
        self.drag = Drag::None;
    }

    pub fn screenshot(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        write_png(path, W, H, 3, &self.canvas.to_rgb()).map_err(|e| format!("cannot write {}: {}", path.display(), e))
    }

    // ---------------------------------------------------------------------------------------------
    // time

    pub fn update(&mut self, dt: f64) {
        let dt = dt.max(0.0);
        self.t += dt;
        if self.notice.as_ref().is_some_and(|(_, until)| *until < self.t) {
            self.notice = None;
        }
        if self.screen == Screen::Loading {
            self.poll_job();
        }
        let playing = self.screen == Screen::Game && self.modal != Modal::Pause;
        let sound = match self.game.as_mut() {
            Some(g) => {
                g.paused = self.user_pause || !playing;
                g.update(dt);
                if g.sim.game_over().is_some() && self.modal == Modal::None && !self.lost_seen && self.screen == Screen::Game {
                    self.modal = Modal::Lost;
                }
                if self.autosave && !g.paused && g.sim.blackout().is_none() && g.sim.game_over().is_none() && g.play_t - self.autosave_at >= AUTOSAVE_S {
                    self.autosave_at = g.play_t;
                    let r = save::save_slot(&g.sim, &self.root, 0, "autosave");
                    if let Err(e) = r {
                        g.say(&format!("autosave failed: {}", e));
                    }
                }
                if self.screen == Screen::Game {
                    g.sound_params(&self.prefs)
                } else {
                    SoundParams { volume: self.prefs.volume * 0.5, muted: self.prefs.muted, ..Default::default() }
                }
            }
            None => SoundParams { volume: self.prefs.volume * 0.5, muted: self.prefs.muted, ..Default::default() },
        };
        if let Ok(mut s) = self.sound.lock() {
            *s = sound;
        }
    }

    fn poll_job(&mut self) {
        let Some(job) = self.job.clone() else { return };
        if !job.is_finished() {
            return;
        }
        self.job = None;
        match job.take() {
            Some(Ok(loaded)) => {
                self.install_game(loaded);
                let warning = job.warnings.lock().ok().and_then(|w| w.first().cloned());
                if let (Some(w), Some(g)) = (warning, self.game.as_mut()) {
                    g.say(&w);
                }
                self.refresh_slots();
            }
            Some(Err(e)) if e == "cancelled" => self.screen = self.job_back,
            Some(Err(e)) => self.job_error = Some(e),
            None => self.screen = self.job_back,
        }
    }

    fn begin(&mut self, req: Request, title: String, back: Screen, slot: Option<u32>) {
        self.job = Some(session::start(self.assets.clone(), req));
        self.job_title = title;
        self.job_error = None;
        self.job_back = back;
        self.pending_slot = slot;
        self.screen = Screen::Loading;
    }

    fn refresh_slots(&mut self) {
        self.slots = save::list_slots(&self.root);
    }

    /// Saves the running game into slot 0 and the preferences; called when the program ends.
    pub fn shutdown(&mut self) {
        if let Some(g) = self.game.as_ref() {
            if g.sim.game_over().is_none() {
                if let Err(e) = save::save_slot(&g.sim, &self.root, 0, "autosave") {
                    eprintln!("autosave failed: {}", e);
                }
            }
        }
        if let Err(e) = self.prefs.save(&self.root) {
            eprintln!("cannot save the preferences: {}", e);
        }
        // a download or an encoder that is still running would outlive the program
        self.assets.geo.ctx.shutdown(crate::ctx::SHUTDOWN_WAIT);
    }

    /// Runs the main loop `body`, then shuts down whichever way it ended: a failure (a window that cannot be drawn
    /// into, a screenshot that cannot be written) must not skip the autosave or leave a download running.
    pub fn run_then_shutdown<T>(&mut self, body: impl FnOnce(&mut App) -> Result<T, String>) -> Result<T, String> {
        let result = body(self);
        self.shutdown();
        result
    }

    // ---------------------------------------------------------------------------------------------
    // events

    pub fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Quit => self.quit = true,
            Ev::Key(k, m) => self.on_key(k, m),
            Ev::Text(s) => self.on_text(&s),
            Ev::Click { x, y, button } => self.on_click(x, y, button),
            Ev::Release { x, y, button } => self.on_release(x, y, button),
            Ev::Move { x, y } => self.on_move(x, y),
            Ev::Wheel { x, y, dy } => self.on_wheel(x, y, dy),
        }
    }

    fn on_text(&mut self, s: &str) {
        if self.screen != Screen::Setup {
            return;
        }
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        if self.setup.focus == F_DATE {
            self.date_auto = false;
        }
        let f = self.setup.focus;
        self.setup.field(f).insert(&clean);
    }

    fn on_key(&mut self, k: Key, m: Mods) {
        match self.screen {
            Screen::Menu => self.menu_key(k),
            Screen::Setup => self.setup_key(k, m),
            Screen::Loading => self.loading_key(k),
            Screen::Saves => self.saves_key(k),
            Screen::Help => {
                if matches!(k, Key::Escape | Key::Enter | Key::Space) {
                    self.screen = self.back;
                }
            }
            Screen::Game => self.game_key(k, m),
        }
    }

    fn on_click(&mut self, x: i32, y: i32, button: u8) {
        self.ui.mouse = (x, y);
        let Some(hit) = self.ui.at(x, y) else { return };
        match hit.act {
            Act::Key(k, m) => {
                if button == 1 {
                    self.on_key(k, m);
                }
            }
            Act::Row(list, i) => self.on_row(list, i, button),
            Act::Area(a) => self.on_area(a, x, y, button),
        }
    }

    fn on_row(&mut self, list: u16, i: usize, button: u8) {
        match list {
            LIST_FIELD => {
                self.setup.focus = i.min(FIELDS - 1);
                let f = self.setup.focus;
                let len = self.setup.field(f).text.chars().count();
                self.setup.field(f).cursor = len;
            }
            LIST_PRESET => {
                self.setup.apply_preset(i);
                self.after_place_change();
            }
            LIST_SLOT => {
                self.slot_sel = i.min(MAX_SLOT as usize);
                self.delete_armed = false;
            }
            _ => {
                let Some(g) = self.game.as_mut() else { return };
                if self.modal != Modal::None || g.sim.blackout().is_some() {
                    return;
                }
                let before = self.prefs.to_text();
                match list {
                    LIST_SENS => {
                        row_click(g, &mut self.prefs, list, i);
                    }
                    LIST_CHART => g.chart.sel = i,
                    LIST_CMD => g.cmd_sel = i,
                    LIST_OBJ => g.obj_sel = i,
                    LIST_SET => {
                        g.set_sel = i;
                        change_setting(&mut self.prefs, i, if button == 3 { -1 } else { 1 });
                    }
                    LIST_PLAN if i < g.plan.len() => {
                        g.plan.remove(i);
                    }
                    _ => {}
                }
                if self.prefs.to_text() != before {
                    let _ = self.prefs.save(&self.root);
                }
            }
        }
    }

    fn on_area(&mut self, area: u16, x: i32, y: i32, button: u8) {
        let Some(g) = self.game.as_mut() else { return };
        if self.screen != Screen::Game || self.modal != Modal::None || g.sim.blackout().is_some() {
            return;
        }
        match area {
            AREA_CAMERA if button == 1 => self.drag = Drag::Camera(x, y),
            AREA_MAP => {
                map_press(g, x, y, button);
                if button == 1 {
                    self.drag = Drag::Map;
                }
            }
            _ => {}
        }
    }

    fn on_move(&mut self, x: i32, y: i32) {
        self.ui.mouse = (x, y);
        let Some(g) = self.game.as_mut() else { return };
        if self.screen != Screen::Game || self.modal != Modal::None {
            return;
        }
        match self.drag {
            Drag::Camera(lx, ly) => {
                camera_drag(g, x - lx, y - ly);
                self.drag = Drag::Camera(x, y);
            }
            Drag::Map => map_move(g, x, y, true),
            Drag::None => {
                if g.page == Page::Map {
                    map_move(g, x, y, false);
                }
            }
        }
    }

    fn on_release(&mut self, x: i32, y: i32, button: u8) {
        self.ui.mouse = (x, y);
        let console = self.screen == Screen::Game && self.modal == Modal::None;
        if let (Some(g), Drag::Map, true) = (self.game.as_mut(), self.drag, console) {
            if g.sim.blackout().is_none() {
                map_release(g, x, y, button);
            }
        }
        if button == 1 {
            self.drag = Drag::None;
        }
    }

    fn on_wheel(&mut self, x: i32, y: i32, dy: i32) {
        if dy == 0 {
            return;
        }
        match self.screen {
            Screen::Saves => self.saves_key(if dy > 0 { Key::Up } else { Key::Down }),
            Screen::Game => {
                let area = self.ui.at(x, y).map(|h| h.act);
                let Some(g) = self.game.as_mut() else { return };
                if self.modal != Modal::None || g.sim.blackout().is_some() {
                    return;
                }
                match area {
                    Some(Act::Area(AREA_CAMERA)) => {
                        g.cam.zoom(if dy > 0 { 0.85 } else { 1.0 / 0.85 });
                        g.dirty = true;
                    }
                    Some(Act::Area(AREA_MAP)) => map_wheel(g, dy),
                    Some(Act::Area(AREA_CHART)) => {
                        g.chart.window = if dy > 0 { g.chart.window.saturating_sub(1) } else { (g.chart.window + 1).min(CHART_WINDOWS_S.len() - 1) };
                    }
                    _ => {
                        let up = if dy > 0 { Key::Up } else { Key::Down };
                        match g.page {
                            Page::Sensors | Page::Charts | Page::Commands | Page::Objects | Page::Settings => self.page_key(up, Mods::NONE),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------------------------------------
    // main menu

    fn has_live_game(&self) -> bool {
        self.game.as_ref().is_some_and(|g| g.sim.game_over().is_none())
    }

    fn menu_items(&self) -> Vec<MenuItem> {
        let any = !self.slots.is_empty();
        let k = |c: char| Act::Key(Key::Char(c), Mods::NONE);
        let mut v = Vec::new();
        if self.has_live_game() {
            v.push(MenuItem { label: "R  RESUME THE GAME".into(), act: k('r'), enabled: true });
        }
        v.push(MenuItem { label: "N  NEW GAME".into(), act: k('n'), enabled: true });
        v.push(MenuItem { label: "C  CONTINUE THE LAST SAVE".into(), act: k('c'), enabled: any });
        v.push(MenuItem { label: "L  LOAD A SAVED GAME".into(), act: k('l'), enabled: any });
        v.push(MenuItem { label: "H  HELP".into(), act: k('h'), enabled: true });
        v.push(MenuItem { label: "Q  QUIT".into(), act: k('q'), enabled: true });
        v
    }

    fn menu_key(&mut self, k: Key) {
        let items = self.menu_items();
        let n = items.len();
        match k {
            Key::Up | Key::Down => {
                let step = if k == Key::Up { n - 1 } else { 1 };
                for _ in 0..n {
                    self.menu_sel = (self.menu_sel + step) % n;
                    if items[self.menu_sel].enabled {
                        break;
                    }
                }
            }
            Key::Enter => {
                if let Some(it) = items.get(self.menu_sel) {
                    if let (true, Act::Key(kk, mm)) = (it.enabled, it.act) {
                        self.menu_key_char(kk, mm);
                    }
                }
            }
            other => self.menu_key_char(other, Mods::NONE),
        }
    }

    fn menu_key_char(&mut self, k: Key, _m: Mods) {
        match k {
            Key::Char('r') if self.has_live_game() => {
                self.screen = Screen::Game;
                self.modal = Modal::None;
                self.user_pause = false;
            }
            Key::Char('n') => self.open_setup(Screen::Menu),
            Key::Char('c') => self.continue_last(),
            Key::Char('l') => self.open_saves(SaveMode::Load, Screen::Menu),
            Key::Char('h') => {
                self.back = Screen::Menu;
                self.screen = Screen::Help;
            }
            Key::Char('q') => self.quit = true,
            _ => {}
        }
    }

    fn continue_last(&mut self) {
        self.refresh_slots();
        let newest = self.slots.iter().max_by(|a, b| a.saved.cmp(&b.saved)).map(|s| s.slot);
        match newest {
            Some(slot) => self.load_slot(slot, Screen::Menu),
            None => self.say("there is no saved game yet"),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // new game

    fn open_setup(&mut self, back: Screen) {
        self.setup_back = back;
        self.screen = Screen::Setup;
        self.preview = None;
    }

    fn after_place_change(&mut self) {
        if self.date_auto {
            self.setup.best_date(clock::now_unix(), Some(&*self.assets.astro));
        }
    }

    fn setup_key(&mut self, k: Key, m: Mods) {
        let now = clock::now_unix();
        let astro = self.assets.astro.clone();
        match k {
            Key::Escape => self.screen = self.setup_back,
            Key::Enter => self.start_from_setup(),
            Key::Tab if m.shift => self.setup.focus = (self.setup.focus + FIELDS - 1) % FIELDS,
            Key::Tab | Key::Down => self.setup.focus = (self.setup.focus + 1) % FIELDS,
            Key::Up => self.setup.focus = (self.setup.focus + FIELDS - 1) % FIELDS,
            Key::F(2) => {
                self.setup.random_place();
                self.after_place_change();
            }
            Key::F(3) => {
                self.setup.random_date(now);
                self.date_auto = false;
            }
            Key::F(4) => {
                self.setup.best_date(now, Some(&*astro));
                self.date_auto = true;
            }
            Key::F(5) => self.setup.adjust_level(-0.1),
            Key::F(6) => self.setup.adjust_level(0.1),
            Key::F(7) | Key::PageUp => {
                self.setup.next_preset(-1);
                self.after_place_change();
            }
            Key::F(8) | Key::PageDown => {
                self.setup.next_preset(1);
                self.after_place_change();
            }
            other => {
                let f = self.setup.focus;
                if matches!(other, Key::Backspace | Key::Delete) && f == F_DATE {
                    self.date_auto = false;
                }
                if matches!(other, Key::Backspace | Key::Delete) && f == F_LON {
                    self.setup.message.clear();
                }
                self.setup.field(f).key(other);
            }
        }
    }

    fn start_from_setup(&mut self) {
        let now = clock::now_unix();
        match self.setup.choice(now, Some(&*self.assets.astro)) {
            Ok(choice) => {
                self.prefs.level = choice.chaos.level();
                let _ = self.prefs.save(&self.root);
                let title = format!("{} {}   {}   randomness {:.3}", setup::lat_text(choice.spec.lat), setup::lon_text(choice.spec.lon), clock::format_utc(choice.spec.unix), choice.chaos.level());
                self.begin(Request::New { spec: choice.spec, chaos: choice.chaos }, title, Screen::Setup, None);
            }
            Err(e) => self.setup.message = e,
        }
    }

    fn refresh_preview(&mut self) {
        let key = format!("{}|{}|{}", self.setup.lon.text, self.setup.lat.text, self.setup.date.text);
        if self.preview.as_ref().is_some_and(|(k, _, _)| *k == key) {
            return;
        }
        let concrete = self.setup.concrete();
        let preview = concrete.and_then(|(lon, lat, t)| setup::preview(&self.assets.astro, lon, lat, t));
        let tile = setup::parse_lon(&self.setup.lon.text).zip(setup::parse_lat(&self.setup.lat.text)).and_then(|(lon, lat)| crate::ctx::TileId::containing(lon, lat)).map(|t| (t, self.assets.geo.ctx.is_ready(t)));
        self.preview = Some((key, preview, tile));
    }

    fn loading_key(&mut self, k: Key) {
        if k != Key::Escape {
            return;
        }
        if let Some(job) = self.job.take() {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.job_error = None;
        self.screen = self.job_back;
    }

    // ---------------------------------------------------------------------------------------------
    // saved games

    fn open_saves(&mut self, mode: SaveMode, back: Screen) {
        self.refresh_slots();
        self.save_mode = mode;
        self.back = back;
        self.screen = Screen::Saves;
        self.delete_armed = false;
        self.save_msg.clear();
        self.slot_sel = match (mode, self.last_slot) {
            (SaveMode::Save, Some(s)) => s as usize,
            (SaveMode::Save, None) => save::next_free_slot(&self.root).unwrap_or(1) as usize,
            (SaveMode::Load, _) => self.slots.iter().max_by(|a, b| a.saved.cmp(&b.saved)).map_or(0, |s| s.slot as usize),
        };
    }

    fn saves_key(&mut self, k: Key) {
        let last = MAX_SLOT as usize;
        match k {
            Key::Escape => {
                self.screen = self.back;
                self.delete_armed = false;
            }
            Key::Up => self.slot_sel = self.slot_sel.saturating_sub(1),
            Key::Down => self.slot_sel = (self.slot_sel + 1).min(last),
            Key::PageUp => self.slot_sel = self.slot_sel.saturating_sub(5),
            Key::PageDown => self.slot_sel = (self.slot_sel + 5).min(last),
            Key::Home => self.slot_sel = 0,
            Key::End => self.slot_sel = last,
            Key::Enter => {
                self.delete_armed = false;
                let slot = self.slot_sel as u32;
                match self.save_mode {
                    SaveMode::Save => self.save_to(slot),
                    SaveMode::Load => {
                        if self.slots.iter().any(|s| s.slot == slot) {
                            self.load_slot(slot, Screen::Saves);
                        } else {
                            self.save_msg = "that slot is empty".to_string();
                        }
                    }
                }
            }
            Key::Char('n') if self.save_mode == SaveMode::Save => match save::next_free_slot(&self.root) {
                Some(slot) => {
                    self.slot_sel = slot as usize;
                    self.save_to(slot);
                }
                None => self.save_msg = "all slots are used: pick one to overwrite".to_string(),
            },
            Key::Char('d') => {
                let slot = self.slot_sel as u32;
                if !self.slots.iter().any(|s| s.slot == slot) {
                    self.save_msg = "that slot is empty".to_string();
                } else if !self.delete_armed || self.armed_slot != slot {
                    self.delete_armed = true;
                    self.armed_slot = slot;
                    self.save_msg = format!("press D again to delete slot {}", slot);
                } else {
                    self.delete_armed = false;
                    self.save_msg = match save::delete_slot(&self.root, slot) {
                        Ok(()) => format!("slot {} deleted", slot),
                        Err(e) => e,
                    };
                    self.refresh_slots();
                }
            }
            _ => {}
        }
        if !matches!(k, Key::Char('d')) {
            self.delete_armed = false;
        }
    }

    fn place_label(&self) -> String {
        let Some(g) = self.game.as_ref() else { return String::new() };
        let p = g.sim.truth_pose();
        let near = setup::PRESETS.iter().map(|pr| (pr.name, dist_bearing(p.lon, p.lat, pr.lon, pr.lat).0)).min_by(|a, b| a.1.total_cmp(&b.1));
        match near {
            Some((name, d)) if d < 150_000.0 => format!("near {}", name),
            _ => format!("{:+.2}, {:+.2}", p.lat, p.lon),
        }
    }

    fn save_to(&mut self, slot: u32) {
        if slot == 0 {
            self.save_msg = "slot 0 holds the automatic saves: pick slot 1 to 20".to_string();
            return;
        }
        let label = self.place_label();
        let Some(g) = self.game.as_ref() else {
            self.save_msg = "there is no game to save".to_string();
            return;
        };
        match save::save_slot(&g.sim, &self.root, slot, &label) {
            Ok(()) => {
                self.last_slot = Some(slot);
                self.refresh_slots();
                self.save_msg = format!("saved to slot {}", slot);
                self.screen = self.back;
                self.say(&format!("game saved to slot {}", slot));
            }
            Err(e) => self.save_msg = e,
        }
    }

    fn load_slot(&mut self, slot: u32, back: Screen) {
        match save::load_slot(&self.root, slot) {
            Ok(state) => {
                let title = format!("saved game {}: {} {}   {}", if slot == 0 { "autosave".to_string() } else { format!("slot {}", slot) }, setup::lat_text(state.lat), setup::lon_text(state.lon), clock::format_utc(state.earth));
                self.begin(Request::Resume(Box::new(state)), title, back, (slot > 0).then_some(slot));
            }
            Err(e) => {
                self.save_msg = format!("cannot load slot {}: {}", slot, e);
                self.say(&self.save_msg.clone());
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // the console

    fn pause_key(&mut self, k: Key) {
        let n = PAUSE_ITEMS.len();
        match k {
            Key::Escape | Key::Char('r') => {
                self.modal = Modal::None;
                self.user_pause = false;
            }
            Key::Up => self.pause_sel = (self.pause_sel + n - 1) % n,
            Key::Down => self.pause_sel = (self.pause_sel + 1) % n,
            Key::Enter => {
                let c = PAUSE_ITEMS[self.pause_sel].key;
                self.pause_key(Key::Char(c));
            }
            Key::Char('s') => self.open_saves(SaveMode::Save, Screen::Game),
            Key::Char('l') => self.open_saves(SaveMode::Load, Screen::Game),
            Key::Char('h') => {
                self.back = Screen::Game;
                self.screen = Screen::Help;
            }
            Key::Char('n') => self.open_setup(Screen::Game),
            Key::Char('m') => {
                self.refresh_slots();
                self.screen = Screen::Menu;
            }
            Key::Char('q') => self.save_and_quit(),
            _ => {}
        }
    }

    /// "Save and quit": the program ends only once the game is on disk; when it cannot be saved the menu says why.
    fn save_and_quit(&mut self) {
        if let Some(g) = self.game.as_ref().filter(|g| g.sim.game_over().is_none()) {
            if let Err(e) = save::save_slot(&g.sim, &self.root, 0, "autosave") {
                self.pause_msg = format!("NOT SAVED, SO NOT QUITTING: {}", e);
                return;
            }
        }
        self.quit = true;
    }

    fn lost_key(&mut self, k: Key) {
        match k {
            Key::Char('l') => self.open_saves(SaveMode::Load, Screen::Game),
            Key::Char('n') => self.open_setup(Screen::Game),
            Key::Char('m') => {
                self.refresh_slots();
                self.screen = Screen::Menu;
            }
            Key::Char('v') | Key::Escape => {
                self.modal = Modal::None;
                self.lost_seen = true;
            }
            _ => {}
        }
    }

    fn game_key(&mut self, k: Key, m: Mods) {
        match self.modal {
            Modal::Pause => return self.pause_key(k),
            Modal::Lost => return self.lost_key(k),
            Modal::None => {}
        }
        let blackout = self.game.as_ref().is_some_and(|g| g.sim.blackout().is_some());
        match k {
            Key::Escape => {
                self.modal = Modal::Pause;
                self.pause_msg.clear();
                self.pause_sel = 0;
                self.drag = Drag::None;
                return;
            }
            Key::F(9) => return self.quick_save(),
            Key::F(10) => {
                self.back = Screen::Game;
                self.screen = Screen::Help;
                return;
            }
            Key::F(12) => return self.take_screenshot(),
            _ => {}
        }
        if blackout {
            return;
        }
        if let Key::F(n) = k {
            if let (Some(page), Some(g)) = (Page::from_f(n), self.game.as_mut()) {
                g.page = page;
                g.dirty = true;
                self.drag = Drag::None;
            }
            return;
        }
        if k == Key::Char('p') {
            self.user_pause = !self.user_pause;
            return;
        }
        let before = self.prefs.to_text();
        self.page_key(k, m);
        if self.prefs.to_text() != before {
            let _ = self.prefs.save(&self.root);
        }
    }

    fn page_key(&mut self, k: Key, m: Mods) {
        let Some(g) = self.game.as_mut() else { return };
        match g.page {
            Page::Camera => {
                if !camera_key(g, k, m) && k != Key::Char('x') {
                    command_key(g, k);
                }
            }
            Page::Sensors => {
                sensors_key(g, &mut self.prefs, k);
            }
            Page::Map => {
                if !map_key(g, k, m) {
                    command_key(g, k);
                }
            }
            Page::Charts => {
                charts_key(g, &mut self.prefs, k, m);
            }
            Page::Commands => {
                if !commands_key(g, k) {
                    command_key(g, k);
                }
            }
            Page::System => {}
            Page::Objects => {
                objects_key(g, k);
            }
            Page::Settings => {
                settings_key(g, &mut self.prefs, k);
            }
        }
    }

    fn quick_save(&mut self) {
        let slot = self.last_slot.filter(|s| *s > 0).or_else(|| save::next_free_slot(&self.root));
        let label = self.place_label();
        let Some(g) = self.game.as_mut() else { return };
        let Some(slot) = slot else {
            g.say("all slots are used: choose one to overwrite in the save screen (Esc, S)");
            return;
        };
        match save::save_slot(&g.sim, &self.root, slot, &label) {
            Ok(()) => {
                g.say(&format!("quick saved to slot {}", slot));
                self.last_slot = Some(slot);
                self.refresh_slots();
            }
            Err(e) => g.say(&e),
        }
    }

    fn take_screenshot(&mut self) {
        let name = format!("mars_{}.png", clock::format_utc(clock::now_unix()).replace([' ', ':'], "_"));
        let path = self.shots_dir.join(name);
        let text = match self.screenshot(&path) {
            Ok(()) => format!("screenshot saved: {}", path.display()),
            Err(e) => e,
        };
        self.say(&text);
    }

    // ---------------------------------------------------------------------------------------------
    // drawing

    pub fn draw(&mut self) -> &Canvas {
        self.frame = self.frame.wrapping_add(1);
        self.canvas.reset_clip();
        self.ui.clear();
        match self.screen {
            Screen::Menu => {
                let items = self.menu_items();
                let ov = self.assets.overview_status().map_or("global map ready".to_string(), |s| format!("global map: {}", s));
                let info = vec![
                    format!("data folder {}   saves folder {} ({} saved games)", self.assets.data.display(), self.root.display(), self.slots.len()),
                    format!("{}   new games: randomness {:.3}   units {} / {}   sound {}", ov, self.prefs.level, self.prefs.units.system().name(), self.prefs.units.coord_style().name(), if self.prefs.muted { "muted" } else { "on" }),
                    "Real Mars: NASA/USGS/ESA/DLR/Caltech maps, NAIF ephemerides, human objects. See the README for sources and licences.".to_string(),
                ];
                let notice = self.notice.as_ref().map(|(s, _)| s.clone());
                let sel = self.menu_sel.min(items.len().saturating_sub(1));
                screens::menu(&mut self.canvas, &mut self.ui, self.frame, self.t, sel, &items, &info, notice.as_deref());
            }
            Screen::Setup => {
                self.refresh_preview();
                let (preview, tile) = match &self.preview {
                    Some((_, p, t)) => (p.as_ref(), *t),
                    None => (None, None),
                };
                screens::setup(&mut self.canvas, &mut self.ui, &self.setup, preview, tile);
            }
            Screen::Loading => {
                screens::loading(&mut self.canvas, &mut self.ui, self.job.as_deref(), &self.job_title, self.frame, self.t, self.job_error.as_deref());
            }
            Screen::Saves => {
                screens::saves(&mut self.canvas, &mut self.ui, self.save_mode, &self.slots, self.slot_sel, &self.save_msg, self.delete_armed);
            }
            Screen::Help => screens::help(&mut self.canvas, &mut self.ui),
            Screen::Game => self.draw_game(),
        }
        &self.canvas
    }

    fn draw_game(&mut self) {
        let Some(g) = self.game.as_mut() else {
            self.screen = Screen::Menu;
            return;
        };
        if let Some(b) = g.sim.blackout().cloned() {
            screens::blackout(&mut self.canvas, &b, g.sim.earth_time(), g.sim.view_time(), self.frame);
            if self.modal == Modal::Pause {
                self.ui.clear();
                screens::pause_menu(&mut self.canvas, &mut self.ui, self.pause_sel, &self.pause_msg);
            }
            return;
        }
        {
            let mut d = Draw { c: &mut self.canvas, ui: &mut self.ui, prefs: &self.prefs, frame: self.frame, t: self.t };
            match g.page {
                Page::Camera => camera(&mut d, g),
                Page::Sensors => sensors(&mut d, g),
                Page::Map => mappage::map(&mut d, g),
                Page::Charts => charts(&mut d, g),
                Page::Commands => commands(&mut d, g),
                Page::System => system(&mut d, g),
                Page::Objects => objects(&mut d, g),
                Page::Settings => settings(&mut d, g),
            }
            frame(&mut d, g);
        }
        let reason = g.sim.game_over().unwrap_or("").to_string();
        match self.modal {
            Modal::Pause => {
                self.ui.clear();
                screens::pause_menu(&mut self.canvas, &mut self.ui, self.pause_sel, &self.pause_msg);
            }
            Modal::Lost => {
                self.ui.clear();
                screens::game_over(&mut self.canvas, &mut self.ui, &reason, self.frame);
            }
            Modal::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::F_LEVEL;
    use crate::ui::Key::*;

    /// An app on the real data, or `None` when the data set is not downloaded.
    pub fn app() -> Option<(App, tempdir::Dir)> {
        let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        if !data.join("spice/de440s.bsp").exists() || !data.join("overview/overview_v1.bin").exists() {
            eprintln!("SKIP: data set not complete");
            return None;
        }
        let dir = tempdir::Dir::new("app");
        let mut app = App::new(&data, dir.path().to_path_buf()).ok()?;
        // F12 in a test must not write into the project's own ./shots
        app.shots_dir = dir.path().join("shots");
        Some((app, dir))
    }

    mod tempdir {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        pub struct Dir(PathBuf);
        impl Dir {
            /// A new, empty directory for every call: tests that run at the same time must not share (or delete) each other's saves.
            pub fn new(tag: &str) -> Dir {
                std::fs::create_dir_all(std::env::temp_dir()).unwrap();
                for _ in 0..1000 {
                    let p = std::env::temp_dir().join(format!("marsrover_{}_{}_{}", tag, std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
                    if std::fs::create_dir(&p).is_ok() {
                        return Dir(p);
                    }
                }
                panic!("no free test directory");
            }
            pub fn path(&self) -> &Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn press(a: &mut App, k: Key) {
        a.handle(Ev::Key(k, Mods::NONE));
    }

    fn click_key(a: &mut App, k: Key) -> bool {
        a.draw();
        let hit = a.ui.hits.iter().find(|h| h.act == Act::Key(k, Mods::NONE)).copied();
        match hit {
            Some(h) => {
                a.handle(Ev::Click { x: h.rect.x + h.rect.w / 2, y: h.rect.y + h.rect.h / 2, button: 1 });
                true
            }
            None => false,
        }
    }

    fn wait_for_game(a: &mut App, limit_s: f64) {
        let t0 = std::time::Instant::now();
        while a.screen == Screen::Loading && t0.elapsed().as_secs_f64() < limit_s {
            a.update(0.05);
            a.draw();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn the_menu_opens_the_setup_and_help_and_goes_back() {
        let Some((mut a, _dir)) = app() else { return };
        a.draw();
        assert_eq!(a.screen, Screen::Menu);
        assert!(!a.menu_items()[1].enabled || a.menu_items().len() == 5, "no saved games in a fresh directory");
        press(&mut a, Char('h'));
        assert_eq!(a.screen, Screen::Help);
        a.draw();
        press(&mut a, Escape);
        assert_eq!(a.screen, Screen::Menu);
        assert!(click_key(&mut a, Char('n')), "the New game button is clickable");
        assert_eq!(a.screen, Screen::Setup);
        assert!(a.wants_text());
        a.draw();
        // type a place and a date into the fields
        a.handle(Ev::Key(Tab, Mods::SHIFT));
        a.handle(Ev::Key(Tab, Mods::SHIFT));
        a.handle(Ev::Key(Tab, Mods::SHIFT));
        a.handle(Ev::Key(Tab, Mods::SHIFT));
        assert_eq!(a.setup.focus, 1);
        for _ in 0..20 {
            press(&mut a, Backspace);
        }
        a.handle(Ev::Text("10 N".into()));
        assert_eq!(a.setup.lat.text, "10 N");
        press(&mut a, F(7));
        assert_ne!(a.setup.lat.text, "10 N", "a place replaces the fields");
        press(&mut a, F(2));
        press(&mut a, F(3));
        assert!(!a.date_auto);
        press(&mut a, F(6));
        a.draw();
        assert!(a.setup.valid(F_LON) && a.setup.valid(F_LEVEL));
        press(&mut a, Escape);
        assert_eq!(a.screen, Screen::Menu);
        press(&mut a, Char('q'));
        assert!(a.quit);
    }

    #[test]
    fn random_keys_clicks_and_waiting_never_break_the_program() {
        let Some((mut a, _dir)) = app() else { return };
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        // stray keys can start new games anywhere: nothing may be downloaded here
        a.assets.geo.ctx.set_offline(true);
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.best_date(clock::now_unix(), Some(&*a.assets.astro));
        a.setup.level.set("1");
        press(&mut a, Enter);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        let mut keys = vec![Up, Down, Left, Right, PageUp, PageDown, Home, End, Enter, Escape, Tab, Backspace, Delete, Space];
        keys.extend((1..=12).map(F));
        keys.extend("abcdefghijklmnopqrstuvwxyz0123456789+-=[]".chars().map(Char));
        let seed: u64 = std::env::var("MARS_FUZZ_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(0x5EED_1221);
        let steps: usize = std::env::var("MARS_FUZZ_STEPS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
        let mut rng = crate::util::Rng::new(seed);
        let started = std::time::Instant::now();
        let mut game_over_seen = false;
        let mut visited = std::collections::BTreeSet::new();
        for step in 0..steps {
            let r = rng.next_u64();
            let (x, y) = ((rng.next_u64() % 820) as i32 - 10, (rng.next_u64() % 620) as i32 - 10);
            match r % 12 {
                0..=4 => {
                    let k = keys[(rng.next_u64() % keys.len() as u64) as usize];
                    let mods = Mods { shift: rng.f32() < 0.2, ctrl: false, alt: false };
                    a.handle(Ev::Key(k, mods));
                }
                5 | 6 => {
                    let b = 1 + (rng.next_u64() % 3) as u8;
                    a.handle(Ev::Click { x, y, button: b });
                    if rng.f32() < 0.7 {
                        a.handle(Ev::Release { x: x + (rng.next_u64() % 40) as i32 - 20, y: y + (rng.next_u64() % 40) as i32 - 20, button: b });
                    }
                }
                7 => a.handle(Ev::Move { x, y }),
                8 => a.handle(Ev::Wheel { x, y, dy: (rng.next_u64() % 5) as i32 - 2 }),
                9 => a.handle(Ev::Text(["x", "12", "N", " ", "-7.5", "e"][(rng.next_u64() % 6) as usize].to_string())),
                _ => {
                    let dt = if rng.f32() < 0.05 { 5.0 + 60.0 * rng.f64() } else { 0.01 + 0.3 * rng.f64() };
                    a.update(dt);
                }
            }
            if step % 4 == 0 {
                a.draw();
            }
            // Q in the pause menu really quits; the test goes on
            a.quit = false;
            visited.insert(format!("{:?}/{:?}", a.screen, a.modal));
            if let Some(g) = a.game() {
                assert!(g.plan.len() <= crate::sim::MAX_WAYPOINTS, "plan of {} points", g.plan.len());
                game_over_seen |= g.sim.game_over().is_some();
            }
            assert!((0.0..=2.0).contains(&a.prefs.level));
            if started.elapsed().as_secs() > 120 {
                break;
            }
        }
        wait_for_game(&mut a, 120.0);
        a.draw();
        let lit = a.canvas.px.iter().filter(|p| **p != pal::BG).count();
        assert!(lit > 1_000, "the last picture holds {} pixels", lit);
        eprintln!("random input: {} s, screen {:?}, game over seen: {}, states {:?}", started.elapsed().as_secs(), a.screen, game_over_seen, visited);
        a.shutdown();
    }

    #[test]
    fn a_game_starts_runs_pauses_saves_and_loads() {
        let Some((mut a, dir)) = app() else { return };
        // Gale's 5 m tile is on disk, so no download is needed
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.best_date(clock::now_unix(), Some(&*a.assets.astro));
        a.setup.level.set("0");
        press(&mut a, Enter);
        assert_eq!(a.screen, Screen::Loading);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        let t0 = a.game().unwrap().sim.earth_time();
        a.update(1.0);
        a.draw();
        let t1 = a.game().unwrap().sim.earth_time();
        assert!((t1 - t0 - 1.0).abs() < 0.2, "the game runs in real time: {} s", t1 - t0);
        // every page draws something and the pages answer to F-keys and to clicks on their tabs
        for n in 1..=8u8 {
            assert!(click_key(&mut a, F(n)), "tab {}", n);
            a.update(0.05);
            a.draw();
            assert_eq!(a.game().unwrap().page, Page::from_f(n).unwrap());
            let lit = a.canvas.px.iter().filter(|p| **p != pal::BG).count();
            assert!(lit > 20_000, "page {} drew {} pixels", n, lit);
        }
        // pause: the clock stands still; Esc opens the menu and resumes
        press(&mut a, F(1));
        press(&mut a, Escape);
        assert_eq!(a.modal, Modal::Pause);
        let t2 = a.game().unwrap().sim.earth_time();
        a.update(2.0);
        a.draw();
        assert_eq!(a.game().unwrap().sim.earth_time(), t2);
        press(&mut a, Escape);
        assert_eq!(a.modal, Modal::None);
        press(&mut a, Char('p'));
        a.update(2.0);
        assert_eq!(a.game().unwrap().sim.earth_time(), t2, "P pauses the console");
        // Resume in the menu ends that pause too
        press(&mut a, Escape);
        press(&mut a, Escape);
        a.update(2.0);
        assert!(a.game().unwrap().sim.earth_time() > t2, "Resume resumes after a pause made with P");
        // so does Resume in the main menu (P, Esc, M, R)
        let t3 = a.game().unwrap().sim.earth_time();
        press(&mut a, Char('p'));
        press(&mut a, Escape);
        press(&mut a, Char('m'));
        assert_eq!(a.screen, Screen::Menu);
        press(&mut a, Char('r'));
        assert_eq!(a.screen, Screen::Game);
        a.update(2.0);
        assert!(a.game().unwrap().sim.earth_time() > t3, "Resume in the main menu ends the pause made with P");
        // F12 puts the picture where the app was told to
        press(&mut a, F(12));
        assert!(std::fs::read_dir(dir.path().join("shots")).is_ok_and(|rd| rd.count() == 1), "a screenshot is written to the shots directory of the app");
        // the simulation moves its own ground when it skips ahead through a blackout: the picture is then built again
        // on that frame (once), so that what is drawn is what the rover drives on; a terrain job that began before
        // and ends after is out of date and is not installed over the new ground
        let drawn_before = Arc::as_ptr(&a.game().unwrap().terrain.gen);
        let origin = a.game().unwrap().sim.ground().origin();
        let (moved, stale_origin) = ((origin.0 + 0.3, origin.1 + 0.2), (origin.0 - 0.3, origin.1 - 0.2));
        {
            let assets = a.assets.clone();
            let g = a.game_mut().unwrap();
            let p = g.sim.view_pose();
            let stale = crate::game::build_world(&assets, g.sim.chaos, stale_origin, p.lon, p.lat).unwrap();
            let began_at = g.sim.ground_gen();
            g.inject_finished_rebase(stale, began_at);
            let ground = session::build_ground(&assets.geo, g.sim.chaos, moved, p.lon, p.lat).unwrap();
            g.sim.install_ground(ground);
        }
        let (mut seen, t0) = (false, std::time::Instant::now());
        while t0.elapsed().as_secs() < 120 {
            a.update(0.05);
            let busy = a.game().unwrap().rebuilding();
            if seen && !busy {
                break;
            }
            seen |= busy;
            if !seen && t0.elapsed().as_secs() >= 5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(seen, "the picture is built again after the simulation re-centred itself");
        let g = a.game().unwrap();
        assert!(!std::ptr::eq(Arc::as_ptr(&g.terrain.gen), drawn_before));
        assert_eq!((g.terrain.gen.world.lon0, g.terrain.gen.world.lat0), moved, "on the frame of the simulation");
        assert_eq!(g.sim.ground().origin(), moved, "the old job did not take the ground back");
        for _ in 0..60 {
            a.update(0.05);
            assert!(!a.game().unwrap().rebuilding(), "built once, not again and again");
        }
        // a waypoint and a command
        press(&mut a, F(3));
        a.update(0.1);
        a.draw();
        let (cx, cy) = (mappage::MAP.x + 200, mappage::MAP.y + 150);
        a.handle(Ev::Move { x: cx, y: cy });
        a.handle(Ev::Click { x: cx, y: cy, button: 1 });
        a.handle(Ev::Release { x: cx, y: cy, button: 1 });
        assert_eq!(a.game().unwrap().plan.len(), 1, "a click on the map adds a waypoint");
        let here = a.game().unwrap().sim.view_pose();
        assert!(a.game_mut().unwrap().add_waypoint(here.lon + 180.0, -here.lat).is_err(), "no waypoint on the other side of the planet");
        assert_eq!(a.game().unwrap().plan.len(), 1);
        press(&mut a, Enter);
        assert_eq!(a.game().unwrap().sim.cmds.len(), 1, "Enter sends the plan");
        assert!(a.game().unwrap().plan.is_empty());
        // save to a slot and load it back
        press(&mut a, Escape);
        press(&mut a, Char('s'));
        assert_eq!(a.screen, Screen::Saves);
        press(&mut a, Char('n'));
        assert_eq!(a.screen, Screen::Game, "saving returns to the game");
        assert!(save::list_slots(dir.path()).iter().any(|s| s.slot == 1));
        press(&mut a, Char('l'));
        assert_eq!(a.screen, Screen::Saves);
        a.slot_sel = 1;
        press(&mut a, Enter);
        assert_eq!(a.screen, Screen::Loading);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        assert_eq!(a.game().unwrap().sim.cmds.len(), 1, "the loaded game keeps its commands");
        // Save and quit does not quit when the game cannot be saved, and says why
        let blocker = dir.path().join("slot0");
        let _ = std::fs::remove_dir_all(&blocker);
        std::fs::write(&blocker, b"a file where the slot's directory belongs").unwrap();
        press(&mut a, Escape);
        press(&mut a, Char('q'));
        assert!(!a.quit, "the game was not saved");
        assert!(a.pause_msg.contains("NOT SAVED"), "{}", a.pause_msg);
        a.draw();
        std::fs::remove_file(&blocker).unwrap();
        press(&mut a, Char('q'));
        assert!(a.quit, "saved, so it quits");
        assert!(save::list_slots(dir.path()).iter().any(|s| s.slot == 0), "and the game is in slot 0");
        a.quit = false;
        // quitting writes the autosave
        a.shutdown();
        assert!(save::list_slots(dir.path()).iter().any(|s| s.slot == 0));
        assert!(dir.path().join("prefs.txt").exists());
    }

    #[test]
    fn a_main_loop_that_fails_still_saves_the_game_and_the_preferences() {
        let Some((mut a, dir)) = app() else { return };
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.best_date(clock::now_unix(), Some(&*a.assets.astro));
        a.setup.level.set("0");
        press(&mut a, Enter);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        // starting a game remembers its level; what the program ends with must be written again
        assert!(save::list_slots(dir.path()).is_empty(), "no autosave yet");
        std::fs::remove_file(dir.path().join("prefs.txt")).unwrap();
        let failure = "the window cannot be drawn into".to_string();
        let result: Result<(), String> = a.run_then_shutdown(|app| {
            app.update(0.1);
            Err(failure.clone())
        });
        assert_eq!(result, Err(failure), "the failure is still reported");
        assert!(save::list_slots(dir.path()).iter().any(|s| s.slot == 0), "the game is in slot 0");
        assert!(dir.path().join("prefs.txt").exists());
    }

    #[test]
    fn the_saves_screen_does_not_trap_and_quick_save_keeps_other_games_safe() {
        let Some((mut a, dir)) = app() else { return };
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        let start = |a: &mut App| {
            a.open_setup(Screen::Menu);
            a.setup.apply_preset(0);
            a.setup.best_date(clock::now_unix(), Some(&*a.assets.astro));
            a.setup.level.set("0");
            press(a, Enter);
            wait_for_game(a, 240.0);
            assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        };
        let saved = |slot: u32| save::list_slots(dir.path()).into_iter().find(|s| s.slot == slot).map(|s| (s.saved, s.game_time));
        start(&mut a);
        press(&mut a, F(9));
        assert_eq!(a.last_slot, Some(1));
        let first = saved(1).expect("slot 1 was written");

        // opening the pause menu while the map button is down must not drop a waypoint on release
        press(&mut a, F(3));
        a.update(0.1);
        a.draw();
        let (cx, cy) = (mappage::MAP.x + 200, mappage::MAP.y + 150);
        a.handle(Ev::Move { x: cx, y: cy });
        a.handle(Ev::Click { x: cx, y: cy, button: 1 });
        press(&mut a, Escape);
        a.handle(Ev::Release { x: cx, y: cy, button: 1 });
        assert!(a.game().unwrap().plan.is_empty());
        press(&mut a, Escape);
        assert_eq!(a.modal, Modal::None);

        // Esc on the loading screen goes back to the saves list and Esc there to the game: no circles
        press(&mut a, Escape);
        press(&mut a, Char('l'));
        assert_eq!(a.screen, Screen::Saves);
        a.slot_sel = 1;
        press(&mut a, Enter);
        assert_eq!(a.screen, Screen::Loading);
        press(&mut a, Escape);
        assert_eq!(a.screen, Screen::Saves);
        press(&mut a, Escape);
        assert_eq!(a.screen, Screen::Game);
        press(&mut a, Escape);
        assert_eq!(a.modal, Modal::None);

        // a new game has no slot of its own yet: F9 takes a free slot instead of overwriting the first game
        start(&mut a);
        assert_eq!(a.last_slot, None);
        press(&mut a, F(9));
        assert_eq!(a.last_slot, Some(2));
        assert_eq!(saved(1), Some(first));

        // D deletes only after a second press on the same slot
        press(&mut a, Escape);
        press(&mut a, Char('s'));
        assert_eq!(a.screen, Screen::Saves);
        a.slot_sel = 1;
        press(&mut a, Char('d'));
        a.slot_sel = 2;
        press(&mut a, Char('d'));
        assert!(saved(2).is_some(), "the second D was for another slot: it only arms that one");
        press(&mut a, Char('d'));
        assert!(saved(2).is_none() && saved(1).is_some());
    }
}

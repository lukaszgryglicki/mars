//! The whole program without SDL: screens, event routing, game flow (new, load, save, pause, loss, blackout) and drawing
//! into an 800x600 canvas. The runner feeds it events and shows the canvas; tests and screenshots drive it directly.

use crate::audio::{self, SoundParams};
use crate::charts::{charts, charts_key};
use crate::clock;
use crate::comms::Node;
use crate::entry::{self, Entry, Outcome, Target};
use crate::game::*;
use crate::gfx::*;
use crate::mappage::{self, map_key, map_move, map_press, map_release, map_wheel};
use crate::pages::*;
use crate::panels::*;
use crate::prefs::Prefs;
use crate::radio;
use crate::save::{self, SlotInfo};
use crate::screens::{self, SaveMode, MenuItem, LIST_FIELD, LIST_PRESET, LIST_SLOT, LIST_WHEN, PAUSE_ITEMS};
use crate::session::{self, Assets, Job, Loaded, Request};
use crate::skymaps::{Resuming, TileKey};
use crate::transfers::Item;
use crate::setup::{self, Preview, Setup, F_DATE, FIELDS};
use crate::ui::*;
use crate::util::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A periodic save or F9 snapshot being written in the background (`App::autosave_min`).
struct SaveJob {
    #[cfg(test)]
    release_on_join: Option<std::fs::File>,
    slot: u32,
    /// The game it saves (`App::game_no`).
    game_no: u64,
    handle: std::thread::JoinHandle<Result<(u32, save::Written), String>>,
}
impl SaveJob {
    fn start(slot: u32, game_no: u64, snap: save::Snapshot) -> Result<Self, String> {
        let handle = std::thread::Builder::new().name("save".to_string()).spawn(move || snap.write_for_game()).map_err(|e| e.to_string())?;
        Ok(Self {
            #[cfg(test)]
            release_on_join: None,
            slot, game_no, handle,
        })
    }
}

pub const INTERRUPTED_FILE: &str = "interrupted.txt";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Quitting {
    Ask,
    Finishing(Option<crate::ctx::TileId>),
}

fn interrupted_sky(root: &Path) -> Option<TileKey> {
    std::fs::read_to_string(root.join(INTERRUPTED_FILE)).ok()?.lines().find_map(TileKey::from_marker)
}

/// The tiles noted in `INTERRUPTED_FILE` of the saves folder `root`.
pub fn interrupted_tiles(root: &Path) -> Vec<crate::ctx::TileId> {
    let text = std::fs::read_to_string(root.join(INTERRUPTED_FILE)).unwrap_or_default();
    let mut v: Vec<crate::ctx::TileId> = text.lines().filter_map(|l| crate::ctx::TileId::parse(l.trim())).collect();
    v.dedup();
    v
}

/// The name of a game (its autosave's): where it started (a place of the list, else its coordinates), when (a moment of
/// the list, else the date), and when it was started, `started` (UTC to a tenth of a second).
pub fn game_name(place: &str, moment: &str, started: f64) -> String {
    let tenths = (started * 10.0).floor() as i64;
    format!("{}, {}, started {}.{} UTC", place, moment, clock::format_utc(tenths.div_euclid(10) as f64), tenths.rem_euclid(10))
}

/// A folder as the menu shows it: its whole path, or "..." and as much of its end as fits `cols` characters.
fn tail(p: &Path, cols: usize) -> String {
    let s = p.display().to_string();
    let n = s.chars().count();
    if n <= cols {
        return s;
    }
    format!("...{}", s.chars().skip(n + 3 - cols).collect::<String>())
}

fn write_interrupted(root: &Path, tiles: &[crate::ctx::TileId], sky: Option<TileKey>) -> std::io::Result<()> {
    let path = root.join(INTERRUPTED_FILE);
    if tiles.is_empty() && sky.is_none() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(root)?;
    let mut text = tiles.iter().map(|t| t.name() + "\n").collect::<String>();
    if let Some(line) = sky.and_then(TileKey::marker) {
        text.push_str(&line);
        text.push('\n');
    }
    let tmp = root.join(format!("{}.{}.tmp", INTERRUPTED_FILE, std::process::id()));
    let result = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() { let _ = std::fs::remove_file(tmp); }
    result
}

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
    /// A number is being typed (`App::entry`).
    Entry,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    None,
    Camera(f32, f32),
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
    /// The dialog that types a number while `modal` is `Modal::Entry`.
    entry: Option<Entry>,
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
    /// The character of the key that has just opened the new-game form: the text that the key types comes as the next event,
    /// and it is no part of what the form is given.
    eat_text: Option<char>,
    /// The modifier keys held down at the last click or wheel turn.
    held: Mods,
    user_pause: bool,
    lost_seen: bool,
    last_slot: Option<u32>,
    /// Slot of the saved game that is being loaded (becomes `last_slot` when it is installed).
    pending_slot: Option<u32>,
    /// The name of the game on the console (`game_name`): its autosave is the slot that holds that name (`save::auto_slot`),
    /// and its manual saves carry it, so that a game loaded from one goes on with the same autosave.
    game_name: String,
    /// The name of the game that is being prepared (becomes `game_name` when it is installed; without one, a name is made).
    pending_name: Option<String>,
    /// X in the pause menu asked once to quit without saving, and the next X quits.
    discard_armed: bool,
    /// The pause menu already saved the game (Q) or the player declined to save (X X).
    skip_exit_save: bool,
    /// Radio level of the game that is being prepared (becomes `prefs.radio` when it is installed): the one of the new
    /// game form, or the one a saved game carries. A game that is cancelled or fails changes nothing.
    pending_radio: Option<f32>,
    /// Tools that only look at the game write no autosave while it runs (`set_autosave`).
    autosave: bool,
    /// Minutes of play between two autosaves, written in the background while the game goes on (0: none; the game is still
    /// saved when the program ends). From `--autosave` or the AUTOSAVE field of the new game form, for the rest of the run.
    autosave_min: u32,
    autosave_at: f64,
    save_job: Option<SaveJob>,
    /// When F9 repeats during a write, keep the latest requested instant for that slot.
    queued_quick: Option<(u32, Box<save::Snapshot>)>,
    /// The blocks of history that each slot holds of the game on the console (`save::snapshot`): a save into the slot
    /// writes only what is new.
    blocks: HashMap<u32, save::Blocks>,
    /// Those of the slot of the game being loaded (they become `blocks` when it is installed).
    pending_blocks: Option<(u32, save::Blocks)>,
    /// Counts the games put on the console: an autosave of a game that is gone keeps nothing for the next one.
    game_no: u64,
    t: f64,
    frame: u32,
    /// Set while the program asks or waits before it closes (a tile of the 5 m imagery was being made).
    quitting: Option<Quitting>,
    quit_item: Option<Item>,
    /// The tiles whose making was stopped at the last quit, finished in the background now: no game begins until they are.
    resume: Vec<(crate::ctx::TileId, Arc<crate::ctx::Progress>)>,
    resume_sky: Option<TileKey>,
    discard_tile: Option<crate::ctx::TileId>,
    quit_error: Option<String>,
}

impl App {
    pub fn new(data: &Path, root: PathBuf) -> Result<App, String> {
        let assets = Arc::new(Assets::open(data)?);
        Ok(App::with_assets(assets, root))
    }

    pub fn with_assets(assets: Arc<Assets>, root: PathBuf) -> App {
        let prefs = Prefs::load(&root);
        let now = clock::now_unix();
        let mut setup = Setup::with_params(prefs.level, prefs.radio, prefs.slope, now, Some(&*assets.astro));
        setup.mast.set(&setup::mast_text(prefs.mast));
        assets.start_overview();
        let slots = save::operator_slots(&root);
        let resume = interrupted_tiles(&root).into_iter().map(|t| (t, assets.geo.ctx.ensure(t))).collect();
        let resume_sky = interrupted_sky(&root);
        if let Some(key) = resume_sky {
            if let Some(m) = assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.as_ref()) {
                m.resume(key);
            }
        }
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
            entry: None,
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
            eat_text: None,
            held: Mods::NONE,
            user_pause: false,
            lost_seen: false,
            last_slot: None,
            pending_slot: None,
            game_name: String::new(),
            pending_name: None,
            discard_armed: false,
            skip_exit_save: false,
            pending_radio: None,
            autosave: true,
            autosave_min: 0,
            autosave_at: 0.0,
            save_job: None,
            queued_quick: None,
            blocks: HashMap::new(),
            pending_blocks: None,
            game_no: 0,
            t: 0.0,
            frame: 0,
            quitting: None,
            quit_item: None,
            resume,
            resume_sky,
            discard_tile: None,
            quit_error: None,
        }
    }

    /// The quit dialog on show, if any (`request_quit`).
    pub fn quitting(&self) -> Option<Quitting> {
        self.quitting
    }

    /// The tiles stopped at the last quit that are still to be made before a game begins, and whether each has failed.
    pub fn resuming(&self) -> Vec<(crate::ctx::TileId, bool)> {
        self.resume.iter().map(|(t, p)| (*t, p.stage() == crate::ctx::Stage::Failed)).collect()
    }

    /// The maps of the sky, which download the tiles of the surveys.
    fn sky_maps(&self) -> Option<Arc<crate::skymaps::SkyMaps>> {
        self.assets.sky.as_ref()?.milkyway.as_ref()?.maps.clone()
    }

    /// The tiles of the sky surveys being downloaded now.
    fn sky_transfers(&self) -> usize {
        self.sky_maps().map_or(0, |m| m.transfers())
    }

    pub fn request_quit(&mut self) {
        if self.quitting.is_some() {
            return self.stop_downloads_and_quit(true);
        }
        let item = self.assets.geo.ctx.transfers.freeze();
        self.quit_or_ask(item);
    }

    fn quit_or_ask(&mut self, item: Option<Item>) {
        self.quit_item = item;
        if let Some(m) = self.sky_maps() {
            m.retain_bands(&[]);
        }
        if self.quit_item.is_some() {
            self.quitting = Some(Quitting::Ask);
            self.drag = Drag::None;
        } else {
            self.quit = true;
        }
    }

    fn finish_download_and_quit(&mut self) {
        let tile = self.assets.geo.ctx.finish_current();
        if let Some(m) = self.sky_maps() {
            m.finish_transfers();
        }
        if tile.is_some() || self.sky_transfers() > 0 {
            self.quitting = Some(Quitting::Finishing(tile));
        } else {
            self.quitting = None;
            self.quit = true;
        }
    }

    fn stop_downloads_and_quit(&mut self, resume: bool) {
        let ctx = &self.assets.geo.ctx;
        if let Some(item) = self.quit_item {
            let mut tiles = interrupted_tiles(&self.root);
            let mut sky = interrupted_sky(&self.root);
            match item {
                Item::Ctx(t) => {
                    tiles.retain(|v| *v != t);
                    if resume && !ctx.is_ready(t) { tiles.push(t); }
                }
                Item::Sky(key) => {
                    if resume && self.sky_maps().is_none_or(|m| m.wants_download(key)) {
                        sky = Some(key);
                    } else if sky == Some(key) {
                        sky = None;
                    }
                }
            }
            if let Err(e) = write_interrupted(&self.root, &tiles, sky) {
                self.quit_error = Some(format!("Cannot update {}: {}", INTERRUPTED_FILE, e));
                return;
            }
            if !resume {
                if let Item::Ctx(t) = item { self.discard_tile = Some(t); }
            }
        }
        ctx.shutdown(std::time::Duration::ZERO);
        if let Some(m) = self.sky_maps() { m.shutdown(std::time::Duration::ZERO); }
        self.quitting = None;
        self.quit = true;
    }

    fn quit_key(&mut self, k: Key) {
        match (self.quitting, k) {
            (Some(Quitting::Ask), Key::Enter | Key::Char('f' | '1')) => self.finish_download_and_quit(),
            (Some(_), Key::Char('s' | '2')) => self.stop_downloads_and_quit(true),
            (Some(Quitting::Ask), Key::Char('d' | '3')) => self.stop_downloads_and_quit(false),
            (Some(Quitting::Ask), Key::Escape | Key::Char('b')) => {
                self.assets.geo.ctx.transfers.unfreeze();
                self.quitting = None;
                self.quit_item = None;
                self.quit_error = None;
                self.skip_exit_save = false;
            }
            _ => {}
        }
    }

    fn downloads_ready(&self) -> bool {
        self.resume.is_empty() && self.resume_sky.is_none()
    }

    fn sky_resume_state(&self) -> Resuming {
        self.sky_maps().and_then(|m| m.resuming()).unwrap_or(Resuming::Failed)
    }

    fn save_resume(&mut self) -> bool {
        let tiles: Vec<_> = self.resume.iter().map(|r| r.0).collect();
        if let Err(e) = write_interrupted(&self.root, &tiles, self.resume_sky) {
            self.say(&format!("Cannot update {}: {}", INTERRUPTED_FILE, e));
            return false;
        }
        true
    }

    fn poll_downloads(&mut self) {
        if let Some(Quitting::Finishing(t)) = self.quitting {
            if t.is_none_or(|t| self.assets.geo.ctx.job(t).is_none_or(|p| p.is_finished())) && self.sky_transfers() == 0 {
                self.quitting = None;
                self.quit = true;
            }
        }
        if self.downloads_ready() || self.quit && self.discard_tile.is_some() {
            return;
        }
        let before = (self.resume.len(), self.resume_sky);
        self.resume.retain(|(_, p)| p.stage() != crate::ctx::Stage::Done);
        if self.resume_sky.is_some() && self.sky_resume_state() == Resuming::Done {
            self.resume_sky = None;
            if let Some(m) = self.sky_maps() { m.forget_resume(); }
        }
        if (self.resume.len(), self.resume_sky) != before && self.save_resume() && self.downloads_ready() {
            self.say("the download stopped at the last quit is finished, a game can begin");
        }
    }

    fn resume_key(&mut self, k: Key) -> bool {
        if let Some(i) = self.resume.iter().position(|(_, p)| p.stage() == crate::ctx::Stage::Failed) {
            let t = self.resume[i].0;
            match k {
                Key::Char('t') => self.resume[i].1 = self.assets.geo.ctx.ensure(t),
                Key::Char('d') => match self.assets.geo.ctx.discard(t) {
                    Ok(()) => {
                        let old = self.resume.remove(i);
                        if self.save_resume() {
                            self.say(&format!("what was made of {} is discarded: it is fetched again when it is needed", t.name()));
                        } else {
                            self.resume.insert(i, old);
                        }
                    }
                    Err(e) => self.say(&format!("{} cannot be discarded: {}", t.name(), e)),
                },
                _ => return false,
            }
            return true;
        }
        let Some(key) = self.resume_sky.filter(|_| self.sky_resume_state() == Resuming::Failed) else { return false };
        match k {
            Key::Char('t') => {
                if let Some(m) = self.sky_maps() { m.resume(key); }
                else { self.say("sky maps unavailable, check the data and JPEG XL tools"); }
            }
            Key::Char('d') => {
                self.resume_sky = None;
                if self.save_resume() {
                    if let Some(m) = self.sky_maps() { m.forget_resume(); }
                } else {
                    self.resume_sky = Some(key);
                }
            }
            _ => return false,
        }
        true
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

    /// Autosaves every `minutes` of play in the background (0: none; else at least `setup::AUTOSAVE_MIN_MINUTES`), and
    /// the new game form says so.
    pub fn set_autosave_minutes(&mut self, minutes: u32) {
        self.autosave_min = minutes;
        self.setup.autosave.set(&minutes.to_string());
    }

    /// The game being prepared, for tests that act at the steps of its loading.
    #[cfg(test)]
    pub(crate) fn loading_job(&self) -> Option<Arc<Job>> {
        self.job.clone()
    }

    /// Prepares a game as the screens do, coming back to `back` when it is left.
    #[cfg(test)]
    pub(crate) fn begin_loading(&mut self, req: Request, back: Screen) {
        self.begin(req, "a test".to_string(), back, None, None);
    }

    #[cfg(test)]
    pub(crate) fn loading_error(&self) -> Option<&str> {
        self.job_error.as_deref()
    }

    /// What a click on the last drawn screen can do (its buttons and rows).
    #[cfg(test)]
    pub(crate) fn clickable(&self) -> Vec<(Rect, Act)> {
        self.ui.hits.iter().map(|h| (h.rect, h.act)).collect()
    }

    pub fn game(&self) -> Option<&Game> {
        self.game.as_ref()
    }

    pub fn game_mut(&mut self) -> Option<&mut Game> {
        self.game.as_mut()
    }

    /// Whether typed characters should arrive as text events (a text field has the focus).
    pub fn wants_text(&self) -> bool {
        self.screen == Screen::Setup || (self.screen == Screen::Game && self.modal == Modal::Entry)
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
        g.share_views(self.prefs.share_vehicles, &mut self.prefs);
        self.game = Some(g);
        self.game_no += 1;
        self.blocks = self.pending_blocks.take().into_iter().collect();
        self.screen = Screen::Game;
        self.modal = Modal::None;
        self.user_pause = false;
        self.lost_seen = false;
        self.autosave_at = 0.0;
        self.skip_exit_save = false;
        self.last_slot = self.pending_slot.take();
        self.game_name = match self.pending_name.take() {
            Some(name) => name,
            None => {
                let g = self.game.as_ref().expect("installed");
                game_name(&self.place_label(), &format!("{} UTC", clock::format_utc(g.sim.earth_time())), clock::now_unix())
            }
        };
        if let Some(r) = self.pending_radio.take() {
            self.prefs.radio = radio::clamp_level(r);
        }
        self.drag = Drag::None;
    }

    pub fn screenshot(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        write_png(path, self.canvas.pw, self.canvas.ph, 3, &self.canvas.to_rgb()).map_err(|e| format!("cannot write {}: {}", path.display(), e))
    }

    /// Draws from now on at `scale` pixels for a pixel of the 800x600 layout (`gfx::Canvas::set_scale`): those that the
    /// window has for it.
    pub fn set_view_scale(&mut self, scale: f32) {
        use crate::pages::{CAM_H, CONTENT_Y};
        self.canvas.set_scale(scale.min(crate::prefs::MAX_SIZE.0 as f32 / crate::gfx::W as f32));
        self.prefs.view_scale = self.canvas.scale();
        self.prefs.camera_pixels = Some((self.canvas.pw, (self.canvas.sy(CONTENT_Y + CAM_H) - self.canvas.sy(CONTENT_Y)) as usize));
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
        self.poll_downloads();
        // a dialog that types a number gives way to the blackout screen and to the loss of the rover
        if self.modal == Modal::Entry && self.game.as_ref().is_none_or(|g| g.sim.blackout().is_some() || g.sim.game_over().is_some()) {
            self.close_entry();
        }
        let playing = self.screen == Screen::Game && self.modal != Modal::Pause;
        let sound = match self.game.as_mut() {
            Some(g) => {
                g.paused = self.user_pause || !playing;
                g.update(dt);
                g.sync_view(&self.prefs, self.screen == Screen::Game && g.sim.blackout().is_none() && g.sim.game_over().is_none());
                if g.sim.game_over().is_some() && self.modal == Modal::None && !self.lost_seen && self.screen == Screen::Game {
                    self.modal = Modal::Lost;
                }
                // the game is taken now and written in the background while it goes on (one autosave at a time)
                if self.autosave && self.autosave_min > 0 && self.save_job.is_none() && !g.paused && g.sim.blackout().is_none() && g.sim.game_over().is_none() && g.play_t - self.autosave_at >= self.autosave_min as f64 * 60.0 {
                    self.autosave_at = g.play_t;
                    let slot = save::auto_slot(&self.root, &self.game_name);
                    let snap = save::snapshot(&g.sim, self.prefs.radio, self.blocks.get(&slot), &self.root, slot, &self.game_name, &self.game_name);
                    match SaveJob::start(slot, self.game_no, snap) {
                        Ok(job) => self.save_job = Some(job),
                        Err(e) => g.say(&format!("autosave failed: {}", e)),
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
        if self.save_job.as_ref().is_some_and(|j| j.handle.is_finished()) {
            if let Some(Err(e)) = self.finish_write() {
                self.say(&e);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn hold_previous_autosave_until_join(&mut self, lock: std::fs::File) {
        let job = self.save_job.as_mut().expect("a pending autosave");
        assert_ne!(job.game_no, self.game_no);
        assert_eq!(job.slot, save::AUTO_FIRST);
        assert!(!job.handle.is_finished());
        job.release_on_join = Some(lock);
    }

    fn finish_write(&mut self) -> Option<Result<u64, String>> {
        let job = self.save_job.take()?;
        #[cfg(test)]
        if let Some(lock) = job.release_on_join {
            lock.unlock().unwrap();
        }
        let ours = job.game_no == self.game_no;
        let quick = save::is_manual(job.slot);
        let result = match job.handle.join().unwrap_or_else(|_| Err("writer stopped".to_string())) {
            Ok((slot, w)) => {
                if ours {
                    self.blocks.insert(slot, w.blocks);
                    if quick {
                        self.last_slot = Some(slot);
                        self.refresh_slots();
                        if self.queued_quick.is_none() { self.say(&format!("quick saved to slot {slot}")); }
                    }
                }
                Ok(w.bytes)
            }
            Err(e) => {
                if ours { self.blocks.remove(&job.slot); }
                Err(format!("{} failed: {e}", if quick { "quick save" } else { "autosave" }))
            }
        };
        if let Some((slot, snap)) = self.queued_quick.take() {
            self.start_quick(slot, *snap);
        }
        Some(result)
    }

    fn finish_save(&mut self) -> Option<Result<u64, String>> {
        let first = self.finish_write()?;
        if self.save_job.is_none() { return Some(first); }
        if let Err(e) = first { eprintln!("{e}"); }
        self.finish_write()
    }

    fn finish_quick(&mut self) {
        if self.queued_quick.is_some() || self.save_job.as_ref().is_some_and(|j| save::is_manual(j.slot)) {
            if let Some(Err(e)) = self.finish_save() { self.say(&e); }
        }
    }

    /// Saves the game on the console into a slot now, after the autosave being written in the background (the two never
    /// write a slot at once, nor the older one last). The blocks of history the slot holds already are not written again;
    /// a save that fails with them is made again whole.
    fn save_now(&mut self, slot: u32, label: &str) -> Result<(), String> {
        self.finish_save();
        let Some(g) = self.game.as_ref() else { return Err("there is no game to save".to_string()) };
        let have = self.blocks.get(&slot);
        let mut r = save::snapshot(&g.sim, self.prefs.radio, have, &self.root, slot, label, &self.game_name).write_for_game();
        if r.is_err() && have.is_some() {
            r = save::snapshot(&g.sim, self.prefs.radio, None, &self.root, slot, label, &self.game_name).write_for_game();
        }
        match r {
            Ok((slot, w)) => {
                self.blocks.insert(slot, w.blocks);
                Ok(())
            }
            Err(e) => {
                self.blocks.remove(&slot);
                Err(e)
            }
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

    fn begin(&mut self, req: Request, title: String, back: Screen, slot: Option<u32>, radio: Option<f32>) {
        if !self.downloads_ready() {
            self.screen = Screen::Menu;
            self.say("a game begins once the download from the last quit finishes (see below)");
            return;
        }
        self.finish_quick();
        self.job = Some(session::start(self.assets.clone(), req));
        self.pending_blocks = None;
        self.job_title = title;
        self.job_error = None;
        self.job_back = back;
        self.pending_slot = slot;
        self.pending_radio = radio;
        self.screen = Screen::Loading;
    }

    fn refresh_slots(&mut self) {
        self.slots = save::operator_slots(&self.root);
    }

    /// Writes the game on the console (one that is not over) into its own autosave slot (`save::auto_slot`), named after it.
    fn autosave_game(&mut self) -> Result<(), String> {
        if self.game.as_ref().is_none_or(|g| g.sim.game_over().is_some()) {
            return Ok(());
        }
        // The previous game may still be publishing its first slot.
        if let Some(Err(e)) = self.finish_save() {
            eprintln!("{e}");
        }
        let name = self.game_name.clone();
        self.save_now(save::auto_slot(&self.root, &name), &name)
    }

    /// Saves the running game into its autosave (unless the player quit without saving) and the preferences; called when
    /// the program ends.
    pub fn shutdown(&mut self) {
        self.assets.geo.ctx.transfers.freeze();
        // an autosave being written is finished first, whatever comes next
        if self.save_job.is_some() {
            eprintln!("finishing the save...");
        }
        if let Some(Err(e)) = self.finish_save() {
            eprintln!("{e}");
        }
        if !self.skip_exit_save {
            if let Err(e) = self.autosave_game() {
                eprintln!("autosave failed: {}", e);
            }
        }
        if let Err(e) = self.prefs.save(&self.root) {
            eprintln!("cannot save the preferences: {}", e);
        }
        // a download or an encoder that is still running would outlive the program
        let sky = self.sky_maps();
        if let Some(m) = &sky {
            m.shutdown(std::time::Duration::ZERO);
        }
        self.assets.geo.ctx.shutdown(crate::ctx::SHUTDOWN_WAIT);
        if let Some(m) = &sky {
            m.shutdown(crate::ctx::SHUTDOWN_WAIT);
        }
        if let Some(t) = self.discard_tile.take() {
            if let Err(e) = self.assets.geo.ctx.discard(t) {
                eprintln!("cannot discard unfinished {}: {}", t.name(), e);
            }
        }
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
        // the text of a key comes right after the key, so only the next event can be the text of the key that opened the form
        let eat = self.eat_text.take();
        match ev {
            Ev::Quit => self.request_quit(),
            // the quit dialog takes the keys and the clicks (its buttons are keys); typed text goes nowhere
            Ev::Text(_) if self.quitting.is_some() => {}
            Ev::Mods(m) => self.held = m,
            // full screen on every screen: the window loop follows `prefs.fullscreen`
            Ev::Key(Key::F(11), _) => self.prefs.fullscreen = !self.prefs.fullscreen,
            Ev::Key(k, m) => self.on_key(k, m),
            Ev::Text(s) if eat.is_some_and(|c| s.to_lowercase() == c.to_lowercase().to_string()) => {}
            Ev::Text(s) => self.on_text(&s),
            Ev::Click { x, y, button } => self.pointer((x as f32, y as f32), Some(button)),
            Ev::Release { x, y, button } => self.on_release(x, y, button),
            Ev::Move { x, y } => self.pointer((x as f32, y as f32), None),
            Ev::Wheel { x, y, dy } => self.on_wheel(x, y, dy),
        }
    }

    fn on_text(&mut self, s: &str) {
        if self.screen == Screen::Game && self.modal == Modal::Entry {
            if let Some(e) = self.entry.as_mut() {
                e.text(s);
            }
            return;
        }
        if self.screen != Screen::Setup {
            return;
        }
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        if self.setup.focus == F_DATE {
            self.date_auto = false;
        }
        let f = self.setup.focus;
        self.setup.field(f).insert(&clean);
        self.setup.message.clear();
    }

    fn on_key(&mut self, k: Key, m: Mods) {
        if self.quitting.is_some() {
            return self.quit_key(k);
        }
        if self.screen == Screen::Menu && self.resume_key(k) {
            return;
        }
        // the sound keys work on every screen but the new-game form and the dialog that types a number, where the same
        // characters (a point, a comma) are typed
        if self.screen != Screen::Setup && self.modal != Modal::Entry && self.sound_key(k, m) {
            return;
        }
        let was = self.screen;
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
        if let (Key::Char(c), true) = (k, was != Screen::Setup && self.screen == Screen::Setup) {
            self.eat_text = Some(c);
        }
    }

    /// `,` lowers and `.` raises the volume (a percent; with Shift 5 %, with Ctrl a tenth of a percent), `/` mutes and
    /// un-mutes. Says what it did.
    fn sound_key(&mut self, k: Key, m: Mods) -> bool {
        if !matches!(k, Key::Char(',' | '.' | '/')) {
            return false;
        }
        if self.prefs.no_sound {
            self.say("there is no sound: the game was started with --no-sound");
            return true;
        }
        let pace = m.pace();
        match k {
            Key::Char(',') => self.prefs.step_volume(-1, pace),
            Key::Char('.') => self.prefs.step_volume(1, pace),
            _ => self.prefs.muted = !self.prefs.muted,
        }
        let _ = self.prefs.save(&self.root);
        let text = if self.prefs.muted { "sound muted: / switches it on".to_string() } else { format!("volume {}", self.prefs.volume_text()) };
        self.say(&text);
        true
    }

    pub(crate) fn pointer(&mut self, pos: (f32, f32), button: Option<u8>) {
        self.eat_text = None;
        let (x, y) = (pos.0.floor() as i32, pos.1.floor() as i32);
        self.ui.mouse = (x, y);
        let Some(button) = button else { return self.on_move(pos) };
        let Some(hit) = self.ui.at(x, y) else { return };
        match hit.act {
            Act::Key(k, m) => {
                if button == 1 {
                    // Shift or Ctrl held at the click: the coarse or the finest step of what the button adjusts
                    self.on_key(k, m.with(self.held));
                }
            }
            Act::Row(list, i) => self.on_row(list, i, button),
            Act::Area(a) => self.on_area(a, pos, button),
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
            LIST_WHEN => {
                self.setup.apply_when(i);
                self.after_when_change();
            }
            LIST_SLOT => {
                if screens::save_rows(&self.slots).contains(&(i as u32)) {
                    self.slot_sel = i;
                }
                self.delete_armed = false;
            }
            LIST_ENTRY => {
                if let (Modal::Entry, Some(e)) = (self.modal, self.entry.as_mut()) {
                    e.set_focus(i);
                }
            }
            _ => {
                let pace = self.held.pace();
                let Some(g) = self.game.as_mut() else { return };
                if self.modal != Modal::None || g.sim.blackout().is_some() {
                    return;
                }
                let before = self.prefs.to_text();
                let mut saves = None;
                let mut typed = None;
                let mut focus = 0;
                match list {
                    LIST_SENS => {
                        row_click(g, &mut self.prefs, list, i);
                    }
                    LIST_CHART => g.chart.sel = i,
                    LIST_CMD => g.cmd_sel = i,
                    LIST_OBJ => g.obj_sel = i,
                    LIST_SET => {
                        g.set_sel = i;
                        match save_row(i) {
                            Some(mode) => saves = (button == 1).then_some(mode),
                            None => edit_setting(g, &mut self.prefs, i, click_step(button), pace),
                        }
                    }
                    // the buttons of a number of the settings: smaller, larger, type it
                    // a button of the page that types one of its numbers: the dialog opens on that number
                    LIST_TYPE if button == 1 => {
                        typed = Target::of_page(g.page, g.set_sel);
                        focus = i;
                    }
                    LIST_SET_BTN if button == 1 => {
                        let row = i / 3;
                        g.set_sel = row;
                        match i % 3 {
                            2 => typed = Target::of_row(row),
                            kind => edit_setting(g, &mut self.prefs, row, if kind == 0 { -1 } else { 1 }, pace),
                        }
                    }
                    LIST_PLAN if i < g.plan.len() => {
                        g.plan.remove(i);
                    }
                    _ => {}
                }
                if self.prefs.to_text() != before {
                    let _ = self.prefs.save(&self.root);
                }
                if let Some(mode) = saves {
                    self.open_saves(mode, Screen::Game);
                }
                if let Some(target) = typed {
                    self.open_entry(target, focus);
                }
            }
        }
    }

    fn on_area(&mut self, area: u16, (x, y): (f32, f32), button: u8) {
        let Some(g) = self.game.as_mut() else { return };
        if self.screen != Screen::Game || self.modal != Modal::None || g.sim.blackout().is_some() {
            return;
        }
        match area {
            AREA_CAMERA if button == 1 => self.drag = Drag::Camera(x, y),
            AREA_MAP => {
                map_press(g, self.ui.mouse.0, self.ui.mouse.1, button);
                if button == 1 {
                    self.drag = Drag::Map;
                }
            }
            _ => {}
        }
    }

    fn on_move(&mut self, (px, py): (f32, f32)) {
        let (x, y) = self.ui.mouse;
        let Some(g) = self.game.as_mut() else { return };
        if self.screen != Screen::Game || self.modal != Modal::None {
            return;
        }
        match self.drag {
            Drag::Camera(lx, ly) => {
                camera_motion(g, (px - lx) as f64, (py - ly) as f64);
                self.drag = Drag::Camera(px, py);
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
            Screen::Setup => {
                // the wheel moves the window of the list under the pointer (three rows a turn), not the choice
                let rows = -3 * dy.signum();
                let at = |r: Rect| (r.x..r.right()).contains(&x) && (r.y..r.bottom()).contains(&y);
                if at(screens::places_rect()) {
                    self.setup.scroll_places(rows);
                } else if at(screens::when_rect()) {
                    self.setup.scroll_whens(rows);
                }
            }
            Screen::Game => {
                let area = self.ui.at(x, y).map(|h| h.act);
                let Some(g) = self.game.as_mut() else { return };
                if self.modal != Modal::None || g.sim.blackout().is_some() {
                    return;
                }
                match area {
                    Some(Act::Area(AREA_CAMERA)) => {
                        let f = CameraView::zoom_factor(self.held.pace(), true);
                        g.cam.zoom(if dy > 0 { f } else { 1.0 / f });
                        g.dirty = true;
                    }
                    Some(Act::Area(AREA_MAP)) => map_wheel(g, dy, self.held.pace()),
                    Some(Act::Area(AREA_CHART)) => {
                        let all = crate::charts::history_s(g);
                        g.chart.zoom_window(dy < 0, self.held.pace(), all);
                    }
                    _ => {
                        let up = if dy > 0 { Key::Up } else { Key::Down };
                        match g.page {
                            Page::Sensors | Page::Charts | Page::Commands | Page::Objects | Page::Settings => {
                                self.page_key(up, Mods::NONE);
                            }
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
        let free = self.downloads_ready();
        v.push(MenuItem { label: "C  CONTINUE THE LAST SAVE".into(), act: k('c'), enabled: any && free });
        v.push(MenuItem { label: "L  LOAD A SAVED GAME".into(), act: k('l'), enabled: any && free });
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
            Key::Char('q') => self.request_quit(),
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

    /// A date of the dates list is a choice of the date: a later change of the place keeps it.
    fn after_when_change(&mut self) {
        self.date_auto = false;
    }

    fn setup_key(&mut self, k: Key, m: Mods) {
        let now = clock::now_unix();
        let astro = self.assets.astro.clone();
        if matches!(k, Key::Backspace | Key::Delete | Key::F(1 | 5 | 6 | 9 | 10 | 12)) {
            self.setup.message.clear();
        }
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
            Key::F(5) => self.setup.adjust_level(-m.pace().pick(0.001, 0.01, 0.1)),
            Key::F(6) => self.setup.adjust_level(m.pace().pick(0.001, 0.01, 0.1)),
            Key::F(1) => self.setup.adjust_radio(-m.pace().pick(0.001, 0.01, 0.1)),
            Key::F(12) => self.setup.adjust_radio(m.pace().pick(0.001, 0.01, 0.1)),
            Key::F(9) => self.setup.adjust_slope(-m.pace().pick(0.01, 0.1, 1.0)),
            Key::F(10) => self.setup.adjust_slope(m.pace().pick(0.01, 0.1, 1.0)),
            Key::F(7) | Key::PageUp => {
                if m.shift {
                    self.setup.next_when(-1);
                    self.after_when_change();
                } else {
                    self.setup.next_preset(-1);
                    self.after_place_change();
                }
            }
            Key::F(8) | Key::PageDown => {
                if m.shift {
                    self.setup.next_when(1);
                    self.after_when_change();
                } else {
                    self.setup.next_preset(1);
                    self.after_place_change();
                }
            }
            other => {
                let f = self.setup.focus;
                if matches!(other, Key::Backspace | Key::Delete) && f == F_DATE {
                    self.date_auto = false;
                }
                self.setup.field(f).key(other);
            }
        }
    }

    fn start_from_setup(&mut self) {
        let now = clock::now_unix();
        match self.setup.choice(now, Some(&*self.assets.astro)) {
            Ok(choice) => {
                self.autosave_min = choice.autosave_min;
                self.prefs.level = choice.chaos.level();
                self.prefs.slope = choice.spec.max_slope_deg;
                self.prefs.mast = choice.spec.mast_m;
                let _ = self.prefs.save(&self.root);
                let title = format!(
                    "{} {}   {}\nrandomness {:.3}   radio level {:.3}   max slope {}°{}{}",
                    setup::lat_text(choice.spec.lat),
                    setup::lon_text(choice.spec.lon),
                    clock::format_utc(choice.spec.unix),
                    choice.chaos.level(),
                    choice.radio,
                    setup::slope_text(choice.spec.max_slope_deg),
                    if choice.spec.mast_m > 0.0 { format!("   camera mast {} m", setup::mast_text(choice.spec.mast_m)) } else { String::new() },
                    if choice.autosave_min > 0 { format!("   autosave every {} min", choice.autosave_min) } else { String::new() }
                );
                self.begin(Request::New { spec: choice.spec, chaos: choice.chaos }, title, Screen::Setup, None, Some(choice.radio));
                let place = self.setup.place_selected().map_or_else(|| format!("{} {}", setup::lat_text(choice.spec.lat), setup::lon_text(choice.spec.lon)), |i| setup::PRESETS[i].name.to_string());
                let moment = self.setup.when_selected().map_or_else(|| format!("{} UTC", clock::format_utc(choice.spec.unix)), |i| setup::WHENS[i].name.to_string());
                self.pending_name = Some(game_name(&place, &moment, now));
            }
            Err(e) => self.setup.message = e,
        }
    }

    fn refresh_preview(&mut self) {
        let key = format!("{}|{}|{}|{}|{}", self.setup.lon.text, self.setup.lat.text, self.setup.date.text, self.setup.level.text, self.setup.seed.text);
        if let Some((_, _, tile)) = self.preview.as_mut().filter(|(k, _, _)| *k == key) {
            if let Some((t, ready)) = tile {
                if !*ready && self.frame.is_multiple_of(60) {
                    *ready = self.assets.geo.ctx.is_ready(*t);
                }
            }
            return;
        }
        let concrete = self.setup.concrete();
        let chaos = self.setup.known_chaos();
        let preview = concrete.and_then(|(lon, lat, t)| setup::preview(&self.assets.astro, lon, lat, t, chaos.as_ref()));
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
        self.finish_quick();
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
        // the keys move along the rows of the list (`screens::save_rows`): the autosaves, then the slots 1..=MAX_SLOT
        let rows = screens::save_rows(&self.slots);
        let at = rows.iter().position(|r| *r as usize == self.slot_sel).unwrap_or(0);
        let mut go = |to: usize| self.slot_sel = rows[to.min(rows.len() - 1)] as usize;
        match k {
            Key::Escape => {
                self.screen = self.back;
                self.delete_armed = false;
            }
            Key::Up => go(at.saturating_sub(1)),
            Key::Down => go(at + 1),
            Key::PageUp => go(at.saturating_sub(5)),
            Key::PageDown => go(at + 5),
            Key::Home => go(0),
            Key::End => go(rows.len() - 1),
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
        let p = g.sim.view_pose();
        let near = setup::PRESETS.iter().map(|pr| (pr.name, dist_bearing(p.lon, p.lat, pr.lon, pr.lat).0)).min_by(|a, b| a.1.total_cmp(&b.1));
        match near {
            Some((name, d)) if d < 150_000.0 => format!("near {}", name),
            _ => format!("{:+.2}, {:+.2}", p.lat, p.lon),
        }
    }

    fn save_to(&mut self, slot: u32) {
        if !save::is_manual(slot) {
            self.save_msg = "the autosaves are written by the game itself: pick slot 1 to 20".to_string();
            return;
        }
        let label = self.place_label();
        if self.game.is_none() {
            self.save_msg = "there is no game to save".to_string();
            return;
        }
        match self.save_now(slot, &label) {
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
        match save::load_slot_blocks(&self.root, slot) {
            Ok((state, blocks)) => {
                let radio = state.radio;
                // the game goes on under its name (with its autosave); a save of the versions before names gets a new one
                let game = save::list_slots(&self.root).into_iter().find(|s| s.slot == slot).map(|s| s.game).filter(|g| !g.is_empty());
                let title = format!(
                    "saved game {}: {} {}   {}\nrandomness {:.3}   radio level {:.3}   max slope {}°",
                    if save::is_auto(slot) { "autosave".to_string() } else { format!("slot {}", slot) },
                    setup::lat_text(state.lat),
                    setup::lon_text(state.lon),
                    clock::format_utc(state.earth),
                    state.level,
                    radio.unwrap_or(self.prefs.radio),
                    setup::slope_text(state.max_slope)
                );
                self.begin(Request::Resume(Box::new(state)), title, back, save::is_manual(slot).then_some(slot), radio);
                self.pending_name = game;
                self.pending_blocks = Some((slot, blocks));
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
        if self.discard_armed && !matches!(k, Key::Char('x') | Key::Enter) {
            self.discard_armed = false;
            self.pause_msg.clear();
        }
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
            Key::Char('x') => self.quit_without_saving(),
            _ => {}
        }
    }

    /// "Save and quit": the program ends only once the game is on disk; when it cannot be saved the menu says why.
    fn save_and_quit(&mut self) {
        let item = self.assets.geo.ctx.transfers.freeze();
        if let Err(e) = self.autosave_game() {
            self.assets.geo.ctx.transfers.unfreeze();
            self.pause_msg = format!("NOT SAVED, SO NOT QUITTING: {}", e);
            return;
        }
        self.skip_exit_save = true;
        self.quit_or_ask(item);
    }

    /// "Quit without saving": the first X asks, the second quits, and the program's end writes no autosave (the saves
    /// that are on disk stay as they are).
    fn quit_without_saving(&mut self) {
        if !self.discard_armed {
            self.discard_armed = true;
            self.pause_msg = "press X again to quit without saving: what happened since the last save is lost".to_string();
            return;
        }
        self.discard_armed = false;
        self.pause_msg.clear();
        self.skip_exit_save = true;
        self.request_quit();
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
            Modal::Entry => return self.entry_key(k, m),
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
            // the vehicle the operator looks through: an orbiter has no blackout of the rover's, so it is turned to in one
            // Ctrl+O: the vehicles share their views (target, following, map, charts, units) or each keeps its own
            Key::Char('o') if m.ctrl => {
                if let Some(g) = self.game.as_mut() {
                    let on = !self.prefs.share_vehicles;
                    self.prefs.share_vehicles = on;
                    g.share_views(on, &mut self.prefs);
                    g.say(if on {
                        "views shared: the rover, LMO and MPO keep one target, following, map, charts and units; each camera stays its own (Ctrl+O: apart)"
                    } else {
                        "views apart: the rover, LMO and MPO each have their own target, following, map, charts and units again (Ctrl+O: share)"
                    });
                    let _ = self.prefs.save(&self.root);
                }
                return;
            }
            Key::Char('o') => {
                if let Some(g) = self.game.as_mut() {
                    let from = g.vehicle;
                    let node = g.switch_vehicle(if m.shift { -1 } else { 1 });
                    let before = self.prefs.to_text();
                    g.carry_prefs(from, &mut self.prefs);
                    if self.prefs.to_text() != before {
                        let _ = self.prefs.save(&self.root);
                    }
                    let own = if g.shared_views { "views shared" } else { "its own target, map, charts and units" };
                    g.say(&match node {
                        Node::Rover => format!("looking through the rover again, {} (O: the next vehicle, Ctrl+O: share views)", own),
                        n => format!("looking through {}: a viewer only, every camera and sensor of the rover in orbit, {} (O: next, Shift+O: back)", n.long(), own),
                    });
                    self.drag = Drag::None;
                }
                return;
            }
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
        // E types a value on the page that has one (the aim of the camera, the scale of the map, ...); Shift+E the height of
        // the camera mast on the commands page, whose E types the speed limit
        if k == Key::Char('e') {
            match self.game.as_ref().and_then(|g| Target::of_page(g.page, g.set_sel)) {
                Some(target) => self.open_entry(target, usize::from(m.shift && target == Target::Speed)),
                None => self.say(entry::NOTHING_TO_TYPE),
            }
            return;
        }
        // the panic key works on every page of the console
        if k == Key::Char('r') {
            if let Some(g) = self.game.as_mut() {
                g.press_recover();
            }
            return;
        }
        let before = self.prefs.to_text();
        self.page_key(k, m);
        if self.prefs.to_text() != before {
            let _ = self.prefs.save(&self.root);
        }
    }

    /// Gives a key to the page on show; false when the page has no use for it.
    fn page_key(&mut self, k: Key, m: Mods) -> bool {
        let Some(g) = self.game.as_mut() else { return false };
        match g.page {
            Page::Camera => camera_key(g, k, m) || (k != Key::Char('x') && command_key(g, k, m)),
            Page::Sensors => sensors_key(g, &mut self.prefs, k),
            Page::Map => map_key(g, k, m) || command_key(g, k, m),
            Page::Charts => charts_key(g, &mut self.prefs, k, m),
            Page::Commands => commands_key(g, k, m) || command_key(g, k, m),
            Page::System => false,
            Page::Objects => objects_key(g, k),
            Page::Settings => match save_row(g.set_sel).filter(|_| matches!(k, Key::Enter | Key::Space)) {
                Some(mode) => {
                    self.open_saves(mode, Screen::Game);
                    true
                }
                // Enter on a number types it (Space still goes to the next of its usual values)
                None => match Target::of_row(g.set_sel).filter(|_| k == Key::Enter) {
                    Some(target) => {
                        self.open_entry(target, 0);
                        true
                    }
                    None => settings_key(g, &mut self.prefs, k, m),
                },
            },
        }
    }

    /// Opens the dialog that types a number (or says why it cannot be typed), with the focus on its field `focus`.
    fn open_entry(&mut self, target: Target, focus: usize) {
        let Some(g) = self.game.as_mut() else { return };
        match entry::open(target, g, &self.prefs) {
            Ok(mut e) => {
                e.set_focus(focus);
                self.entry = Some(e);
                self.modal = Modal::Entry;
                self.drag = Drag::None;
            }
            Err(why) => g.say(&why),
        }
    }

    fn close_entry(&mut self) {
        self.entry = None;
        if self.modal == Modal::Entry {
            self.modal = Modal::None;
        }
    }

    fn entry_key(&mut self, k: Key, m: Mods) {
        let Some(e) = self.entry.as_mut() else {
            self.modal = Modal::None;
            return;
        };
        match e.key(k, m) {
            Outcome::Open => {}
            Outcome::Cancel => self.close_entry(),
            Outcome::Apply => {
                let Some(g) = self.game.as_mut() else { return self.close_entry() };
                let before = self.prefs.to_text();
                match entry::apply(e, g, &mut self.prefs) {
                    Ok(done) => {
                        g.say(&done);
                        self.close_entry();
                    }
                    Err(why) => e.error = Some(why),
                }
                if self.prefs.to_text() != before {
                    let _ = self.prefs.save(&self.root);
                }
            }
        }
    }

    fn start_quick(&mut self, slot: u32, snap: save::Snapshot) {
        match SaveJob::start(slot, self.game_no, snap) {
            Ok(job) => self.save_job = Some(job),
            Err(e) => self.say(&format!("quick save failed: {e}")),
        }
    }

    fn quick_save(&mut self) {
        let active = self.save_job.as_ref().filter(|j| j.game_no == self.game_no && save::is_manual(j.slot));
        let slot = active.map(|j| j.slot).or_else(|| self.queued_quick.as_ref().map(|q| q.0))
            .or_else(|| self.last_slot.filter(|s| save::is_manual(*s))).or_else(|| save::next_free_slot(&self.root));
        let label = self.place_label();
        let Some(g) = self.game.as_mut() else { return };
        let Some(slot) = slot else {
            g.say("all slots are used: choose one to overwrite in the save screen (Esc, S)");
            return;
        };
        if g.interactive() {
            let snap = save::snapshot(&g.sim, self.prefs.radio, self.blocks.get(&slot), &self.root, slot, &label, &self.game_name);
            g.say(&format!("saving to slot {slot}"));
            if self.save_job.is_some() {
                self.queued_quick = Some((slot, Box::new(snap)));
            } else {
                self.start_quick(slot, snap);
            }
            return;
        }
        match self.save_now(slot, &label) {
            Ok(()) => {
                self.say(&format!("quick saved to slot {}", slot));
                self.last_slot = Some(slot);
                self.refresh_slots();
            }
            Err(e) => self.say(&e),
        }
    }

    fn save_shot(&self, stamp: &str) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(&self.shots_dir)?;
        let mut path = self.shots_dir.join(format!("mars_{stamp}.png"));
        let mut index = 0u32;
        let file = loop {
            match std::fs::File::create_new(&path) {
                Ok(file) => break file,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    index += 1;
                    path = self.shots_dir.join(format!("mars_{stamp}_{index}.png"));
                }
                Err(err) => return Err(err),
            }
        };
        write_png_file(file, self.canvas.pw, self.canvas.ph, 3, &self.canvas.to_rgb()).inspect_err(|_| {
            let _ = std::fs::remove_file(&path);
        })?;
        Ok(path)
    }

    fn take_screenshot(&mut self) {
        let stamp = clock::format_utc(clock::now_unix()).replace([' ', ':'], "_");
        let text = match self.save_shot(&stamp) {
            Ok(path) => format!("screenshot saved: {}", path.display()),
            Err(e) => format!("cannot write screenshot in {}: {e}", self.shots_dir.display()),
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
                    format!("data folder {}   saves folder {} ({} saved games)", tail(&self.assets.data, 44), tail(&self.root, 44), self.slots.len()),
                    format!("{}   units {} / {}   sound {}", ov, self.prefs.units.system().name(), self.prefs.units.coord_style().name(), self.prefs.sound_text()),
                    format!(
                        "new games: randomness {:.3}   radio level {:.3}   max slope {}\u{b0}   (the New game form sets all three)",
                        self.setup.level_value().unwrap_or(self.prefs.level),
                        self.setup.radio_value().unwrap_or(self.prefs.radio),
                        setup::slope_text(self.setup.slope_value().unwrap_or(self.prefs.slope))
                    ),
                    "Real Mars: NASA/USGS/ESA/DLR/Caltech maps, NAIF ephemerides, human objects. See the README for sources and licences.".to_string(),
                ];
                let notice = self.notice.as_ref().map(|(s, _)| s.clone());
                let sel = self.menu_sel.min(items.len().saturating_sub(1));
                screens::menu(&mut self.canvas, &mut self.ui, self.frame, self.t, sel, &items, &info, notice.as_deref());
                if !self.downloads_ready() {
                    let mut rows: Vec<(String, String, f32, bool)> = self.resume.iter().map(|(t, p)| (t.name(), p.label(), p.fraction(), p.stage() == crate::ctx::Stage::Failed)).collect();
                    if let Some(key) = self.resume_sky {
                        let failed = self.sky_resume_state() == Resuming::Failed;
                        let label = if failed { "failed" } else { "fetching" };
                        rows.push(("SKY".into(), format!("{} {}", label, key.marker().unwrap_or_default()), 0.0, failed));
                    }
                    screens::resume_panel(&mut self.canvas, &mut self.ui, &rows);
                }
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
        if let Some(q) = self.quitting {
            // over every screen, and only its buttons can be clicked
            self.ui.clear();
            let ctx = &self.assets.geo.ctx;
            let (tile, p) = match q {
                Quitting::Finishing(t) => (t, t.and_then(|t| ctx.job(t))),
                Quitting::Ask => ctx.current().map_or((None, None), |(t, p)| (Some(t), Some(p))),
            };
            let waiting = ctx.running().iter().filter(|(t, _)| Some(*t) != tile).count();
            let (label, fraction) = p.map_or((String::new(), 0.0), |p| (p.label(), p.fraction()));
            let sky = self.sky_transfers();
            screens::quit_dialog(&mut self.canvas, &mut self.ui, q, &tile.map(|t| t.name()).unwrap_or_default(), &label, fraction, waiting, sky);
            if let Some(e) = &self.quit_error {
                self.canvas.text_aligned(400, 460, &ellipsize(e, 90), pal::RED, &SMALL, 1, Align::Center);
            }
        }
        &self.canvas
    }

    fn draw_game(&mut self) {
        let Some(g) = self.game.as_mut() else {
            self.screen = Screen::Menu;
            return;
        };
        if let Some(b) = g.sim.blackout().cloned() {
            screens::blackout(&mut self.canvas, &b, g.sim.earth_time(), g.sim.view_time(), self.frame, crate::radio::noise(self.prefs.radio));
            system_pad(&mut self.canvas, &mut self.ui, &self.prefs, None);
            if self.modal == Modal::Pause {
                self.ui.clear();
                screens::pause_menu(&mut self.canvas, &mut self.ui, self.pause_sel, &self.pause_msg);
            }
            return;
        }
        {
            crate::pages::clear_gaps(&mut self.canvas);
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
            Modal::Entry => {
                self.ui.clear();
                if let Some(e) = self.entry.as_ref() {
                    entry::draw(&mut self.canvas, &mut self.ui, e);
                }
            }
            Modal::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::{F_LEVEL, F_LON, F_RADIO};
    use crate::ui::Key::*;

    /// An app on the real data, or `None` (and a line that says so) when the data set is not downloaded; data that is there
    /// but does not open fails the test.
    pub fn app() -> Option<(App, tempdir::Dir)> {
        let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        if !data.join("overview/overview_v1.bin").exists() {
            eprintln!("SKIP: data set not complete (no global map cache)");
            return None;
        }
        let assets = Arc::new(crate::session::test_assets(&data)?);
        let dir = tempdir::Dir::new("app");
        let mut app = App::with_assets(assets, dir.path().to_path_buf());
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

    #[test]
    fn a_quit_while_tiles_of_the_sky_download_asks_then_finishes_them_starting_no_other_or_stops_them_and_one_without_downloads_is_at_once() {
        use crate::skymaps::{tests::Server, SkyBand};
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        if std::process::Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: curl missing");
            return;
        }
        // the sky of the program asks a server that holds every answer back: nothing is ever written into the data
        let held = |a: &App| {
            let maps = a.sky_maps()?;
            let server = Server::start();
            server.open.store(false, Ordering::Relaxed);
            maps.serve_from(&server.base);
            maps.set_offline(false);
            Some((maps, server))
        };
        let radec = |ra: f64, dec: f64| {
            let (ra, dec) = (ra.to_radians(), dec.to_radians());
            crate::util::V3::new(dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin())
        };
        // a close look (0.01 degree on 640 pixels) wants the finest tile of Pan-STARRS at each place
        let foot = 0.01f64.to_radians() / 640.0;
        let look = |maps: &crate::skymaps::SkyMaps, dirs: &[crate::util::V3], n: usize| {
            let t0 = Instant::now();
            while maps.transfers() < n && t0.elapsed() < Duration::from_secs(10) {
                drop(maps.view(SkyBand::Visible, foot, dirs, &[]));
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(maps.transfers(), n, "the tiles are on their way");
        };
        // the requests reach the server a moment after curl starts
        let asked = |server: &Server, n: usize| {
            let t0 = Instant::now();
            while server.hits().len() < n && t0.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(server.hits().len(), n);
        };
        let buttons = |a: &mut App| {
            a.draw();
            a.clickable().into_iter().map(|h| h.1).collect::<Vec<Act>>()
        };
        let Some((mut a, _dir)) = app() else { return };
        a.assets.geo.ctx.set_offline(true);
        let Some((maps, server)) = held(&a) else {
            eprintln!("SKIP: no maps of the sky");
            return;
        };
        // nothing on its way: Q quits at once
        press(&mut a, Char('q'));
        assert_eq!((a.quitting(), a.quit), (None, true));
        a.quit = false;
        a.assets.geo.ctx.transfers.unfreeze();
        look(&maps, &[radec(17.3, 33.3), radec(201.7, 21.9)], 1);
        asked(&server, 1);
        // Q asks, with a button for each choice
        press(&mut a, Char('q'));
        assert_eq!((a.quitting(), a.quit), (Some(Quitting::Ask), false));
        let acts = buttons(&mut a);
        assert!([Enter, Char('s'), Char('d'), Escape].iter().all(|k| acts.contains(&Act::Key(*k, Mods::NONE))), "{:?}", acts);
        // ENTER (the default) finishes the tiles on their way; a tile a view asks for now never starts
        press(&mut a, Enter);
        assert_eq!((a.quitting(), a.quit), (Some(Quitting::Finishing(None)), false));
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(600) {
            drop(maps.view(SkyBand::Visible, foot, &[radec(300.2, 11.4)], &[]));
            a.update(0.1);
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!((server.hits().len(), maps.transfers()), (1, 1), "nothing new starts: {:?}", server.hits());
        assert!(!a.quit, "the program waits for them");
        assert_eq!(buttons(&mut a), vec![Act::Key(Char('s'), Mods::NONE)], "while they finish, only S (stop now)");
        // they end (the server goes; nothing is written), then the program closes
        drop(server);
        let t0 = Instant::now();
        while !a.quit && t0.elapsed() < Duration::from_secs(30) {
            a.update(0.1);
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(a.quit && maps.transfers() == 0, "it quit once they ended");
        a.shutdown();
        // S stops them now: curl is killed though its server still holds the answer
        let Some((mut b, _dir2)) = app() else { return };
        b.assets.geo.ctx.set_offline(true);
        let (maps, server) = held(&b).expect("the maps of the sky");
        look(&maps, &[radec(17.3, 33.3)], 1);
        asked(&server, 1);
        press(&mut b, Char('q'));
        assert_eq!(b.quitting(), Some(Quitting::Ask));
        press(&mut b, Char('s'));
        assert_eq!((b.quitting(), b.quit), (None, true));
        let t0 = Instant::now();
        b.shutdown();
        assert!(maps.transfers() == 0 && t0.elapsed() < Duration::from_secs(5), "stopped in {:?}", t0.elapsed());
        assert!(!server.open.load(Ordering::Relaxed) && server.hits().len() == 1);
        let key = interrupted_sky(&b.root).expect("exact sky item saved");
        assert_eq!(TileKey::from_marker(&key.marker().unwrap()), Some(key));
    }

    /// Clicks the region that does `act`; false when the screen has none.
    fn click_act(a: &mut App, act: Act) -> bool {
        a.draw();
        let hit = a.ui.hits.iter().rev().find(|h| h.act == act).copied();
        if let Some(h) = hit {
            a.handle(Ev::Click { x: h.rect.x + h.rect.w / 2, y: h.rect.y + h.rect.h / 2, button: 1 });
        }
        hit.is_some()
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
        for _ in 0..FIELDS - 1 {
            a.handle(Ev::Key(Tab, Mods::SHIFT));
        }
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

    /// SDL sends a key and then the text it types: the N that opens the new-game form from the menu must not type itself into
    /// the first field of the form (which then failed its check when Enter started the game), with Shift neither; what is typed
    /// after it is typed, and a click on New game swallows nothing.
    #[test]
    fn the_key_that_opens_the_new_game_form_does_not_type_itself_into_it() {
        let Some((mut a, _dir)) = app() else { return };
        let texts = |a: &App| (0..FIELDS).map(|i| a.setup.field_ref(i).text.clone()).collect::<Vec<_>>();
        let before = texts(&a);
        for (m, typed) in [(Mods::NONE, "n"), (Mods::SHIFT, "N")] {
            a.handle(Ev::Key(Char('n'), m));
            a.handle(Ev::Text(typed.into()));
            assert_eq!(a.screen, Screen::Setup);
            assert_eq!(texts(&a), before, "{} typed nothing into the form", typed);
            assert!((0..FIELDS).all(|i| a.setup.valid(i)), "Enter can start the game");
            press(&mut a, Escape);
            assert_eq!(a.screen, Screen::Menu);
        }
        press(&mut a, Char('n'));
        a.handle(Ev::Text("n".into()));
        a.handle(Ev::Text("n".into()));
        let f = a.setup.focus;
        assert_eq!(a.setup.field_ref(f).text, format!("{}n", before[f]), "a second n is typed");
        press(&mut a, Escape);
        a.setup.field(f).set(&before[f]);
        assert!(click_key(&mut a, Char('n')));
        a.handle(Ev::Release { x: 0, y: 0, button: 1 });
        a.handle(Ev::Text("n".into()));
        assert_eq!(a.setup.field_ref(f).text, format!("{}n", before[f]), "after a click the n that is typed is typed");
    }

    #[test]
    fn the_new_game_form_picks_places_and_dates_from_its_lists_by_keys_the_wheel_and_clicks() {
        let Some((mut a, _dir)) = app() else { return };
        press(&mut a, Char('n'));
        assert_eq!(a.screen, Screen::Setup);
        assert!(a.date_auto, "the date follows the place until a date is chosen");
        // F8 walks down the places and the window of the list follows the choice
        for k in 1..setup::PRESETS.len() {
            press(&mut a, F(8));
            assert_eq!(a.setup.preset, k);
            assert!((a.setup.place_top..a.setup.place_top + setup::PLACE_ROWS).contains(&k), "place {} is in view", k);
        }
        press(&mut a, F(8));
        assert_eq!((a.setup.preset, a.setup.place_top), (0, 0), "after the last place comes the first");
        press(&mut a, PageUp);
        assert_eq!(a.setup.preset, setup::PRESETS.len() - 1, "PageUp goes back");
        a.draw();
        assert!(a.ui.hits.iter().any(|h| h.act == Act::Row(LIST_PRESET, setup::PRESETS.len() - 1)), "and the place is in view");
        assert!(a.date_auto, "the places leave the date to the best moment");

        // Shift+F8 walks the dates: a date with a place brings the place, and the date is then a choice of its own
        a.handle(Ev::Key(F(8), Mods::SHIFT));
        let first = &setup::WHENS[0];
        assert_eq!((a.setup.date.text.as_str(), a.setup.when_selected(), a.date_auto), (first.utc, Some(0), false));
        assert_eq!(setup::PRESETS[a.setup.preset].name, first.place.unwrap());
        press(&mut a, F(8));
        assert_eq!(a.setup.date.text, first.utc, "a later place keeps the date");
        a.handle(Ev::Key(PageDown, Mods::SHIFT));
        assert_eq!(a.setup.when_selected(), Some(1));
        a.handle(Ev::Key(PageUp, Mods::SHIFT));
        a.handle(Ev::Key(F(7), Mods::SHIFT));
        assert_eq!(a.setup.when_selected(), Some(setup::WHENS.len() - 1), "before the first date is the last one");
        // typing another date takes the mark off the list
        a.setup.focus = F_DATE;
        press(&mut a, Backspace);
        assert_eq!(a.setup.when_selected(), None);

        // the wheel moves the list under the pointer by three rows and leaves the choices alone
        let (places, whens) = (screens::places_rect(), screens::when_rect());
        a.setup.place_top = 0;
        a.setup.when_top = 0;
        let chosen = (a.setup.preset, a.setup.when_selected());
        a.handle(Ev::Wheel { x: places.x + 20, y: places.y + 40, dy: -1 });
        assert_eq!((a.setup.place_top, a.setup.when_top), (3, 0));
        a.handle(Ev::Wheel { x: whens.x + 20, y: whens.y + 30, dy: -1 });
        assert_eq!((a.setup.place_top, a.setup.when_top), (3, 3));
        a.handle(Ev::Wheel { x: places.x + 20, y: places.y + 40, dy: 1 });
        assert_eq!(a.setup.place_top, 0);
        a.handle(Ev::Wheel { x: 100, y: 200, dy: -1 });
        assert_eq!((a.setup.place_top, a.setup.when_top), (0, 3), "over the fields it does nothing");
        assert_eq!((a.setup.preset, a.setup.when_selected()), chosen);

        // a click on a row of a list is that choice
        a.draw();
        click_row(&mut a, LIST_PRESET, 3, 1);
        assert_eq!(a.setup.preset, 3);
        let phoenix = setup::WHENS.iter().position(|w| w.name == "Phoenix lands").unwrap();
        a.setup.when_top = phoenix - 1;
        a.draw();
        click_row(&mut a, LIST_WHEN, phoenix, 1);
        let w = &setup::WHENS[phoenix];
        assert_eq!((a.setup.when_selected(), a.setup.date.text.as_str(), a.date_auto), (Some(phoenix), w.utc, false));
        assert_eq!(setup::PRESETS[a.setup.preset].name, w.place.unwrap());
        a.draw();
        // and the game starts at that place and moment
        let c = a.setup.choice(clock::now_unix(), Some(&*a.assets.astro)).unwrap();
        assert_eq!(c.spec.unix, clock::parse_utc(w.utc).unwrap());
        assert!((c.spec.lat - setup::PRESETS[a.setup.preset].lat).abs() < 2e-4);
    }

    #[test]
    fn the_new_game_form_sets_the_radio_level_by_keys_buttons_and_typing_and_refuses_nonsense() {
        let Some((mut a, _dir)) = app() else { return };
        let tv = a.prefs.tv;
        press(&mut a, Char('n'));
        assert_eq!((a.screen, a.setup.radio.text.as_str()), (Screen::Setup, "1.000"), "the form starts with the radio level of the run");
        // F12 raises and F1 lowers it: a hundredth a press, a tenth with Shift, a thousandth with Ctrl
        press(&mut a, F(12));
        assert_eq!(a.setup.radio.text, "1.010");
        a.handle(Ev::Key(F(12), Mods::SHIFT));
        assert_eq!(a.setup.radio.text, "1.110");
        a.handle(Ev::Key(F(1), Mods::CTRL));
        assert_eq!(a.setup.radio.text, "1.109");
        press(&mut a, F(1));
        assert_eq!(a.setup.radio.text, "1.099");
        // the buttons on the form do the same, and the other parameters stay as they were
        assert!(click_key(&mut a, F(12)) && click_key(&mut a, F(12)));
        assert_eq!(a.setup.radio.text, "1.119");
        assert!(click_key(&mut a, F(1)));
        assert_eq!(a.setup.radio.text, "1.109");
        assert_eq!((a.setup.level.text.as_str(), a.setup.slope.text.as_str()), ("1.000", "14"));
        // both ends are reached and stopped at
        for _ in 0..30 {
            a.handle(Ev::Key(F(1), Mods::SHIFT));
        }
        assert_eq!(a.setup.radio.text, "0.000");
        for _ in 0..30 {
            a.handle(Ev::Key(F(12), Mods::SHIFT));
        }
        assert_eq!(a.setup.radio.text, "2.000");
        // a click on its row focuses the field and the digits typed go into it
        click_row(&mut a, LIST_FIELD, F_RADIO, 1);
        assert_eq!(a.setup.focus, F_RADIO);
        for _ in 0..20 {
            press(&mut a, Backspace);
        }
        a.handle(Ev::Text("0.002".into()));
        assert_eq!(a.setup.radio.text, "0.002");
        a.draw();
        assert!(a.setup.valid(F_RADIO));
        // Tab and the arrows go through all fields, the radio level being one of them
        a.setup.focus = F_LEVEL;
        press(&mut a, Tab);
        assert_eq!(a.setup.focus, F_RADIO);
        press(&mut a, Down);
        assert_eq!(a.setup.focus, setup::F_SLOPE);
        press(&mut a, Up);
        press(&mut a, Up);
        assert_eq!(a.setup.focus, F_LEVEL);
        // nonsense is refused with the reason, and no game is started
        for bad in ["abc", "2.5", "-1", ""] {
            a.setup.radio.set(bad);
            press(&mut a, Enter);
            assert_eq!(a.screen, Screen::Setup, "{:?} starts no game", bad);
            assert!(a.job.is_none() && a.setup.message.contains("radio level"), "{:?}: {}", bad, a.setup.message);
        }
        a.setup.focus = F_RADIO;
        a.handle(Ev::Text("0".into()));
        assert!(a.setup.valid(F_RADIO) && a.setup.message.is_empty(), "{}", a.setup.message);
        for k in [Backspace, Delete, F(1), F(12)] {
            a.setup.radio.set("-1");
            press(&mut a, Enter);
            assert!(a.setup.message.contains("radio level"));
            press(&mut a, k);
            assert!(a.setup.message.is_empty(), "{k:?} leaves the warning");
        }
        assert_eq!(a.prefs.tv, tv, "the Old-TV effect is another setting");
    }

    #[test]
    fn f11_switches_full_screen_on_every_screen_and_it_is_not_remembered() {
        let Some((mut a, dir)) = app() else { return };
        assert!(!a.prefs.fullscreen);
        press(&mut a, Key::F(11));
        assert!(a.prefs.fullscreen, "on the menu");
        press(&mut a, Char('n'));
        assert_eq!(a.screen, Screen::Setup);
        press(&mut a, Key::F(11));
        assert!(!a.prefs.fullscreen, "on the start screen, where the keys are typed into fields");
        assert!(a.setup.field(a.setup.focus).text.chars().all(|c| !c.is_control()));
        press(&mut a, Key::F(11));
        a.prefs.save(dir.path()).unwrap();
        assert!(!Prefs::load(dir.path()).fullscreen, "a game opens in a window unless --fullscreen says otherwise");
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
        keys.extend("abcdefghijklmnopqrstuvwxyz0123456789+-=[],./".chars().map(Char));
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
        let first = a.save_shot("same_second").unwrap();
        let data = std::fs::read(&first).unwrap();
        a.canvas.px.fill(0);
        let second = a.save_shot("same_second").unwrap();
        assert_ne!(first, second);
        assert_ne!(data, std::fs::read(second).unwrap());
        assert_eq!(data, std::fs::read(first).unwrap());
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
            let stale = crate::game::build_world(&assets, g.tiles.view(), g.sim.chaos, stale_origin, p.lon, p.lat).unwrap();
            let began_at = g.sim.ground_gen();
            g.inject_finished_rebase(stale, began_at);
            let ground = session::build_ground(&assets.geo, g.tiles.view(), g.sim.chaos, moved, p.lon, p.lat).unwrap();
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
        let blocker = save::slot_dir(dir.path(), save::auto_slot(dir.path(), &a.game_name));
        let _ = std::fs::remove_dir_all(&blocker);
        std::fs::write(&blocker, b"a file where the slot's directory belongs").unwrap();
        press(&mut a, Escape);
        press(&mut a, Char('q'));
        assert!(!a.quit, "the game was not saved");
        assert!(a.quitting().is_none() && !a.assets.geo.ctx.transfers.frozen());
        assert!(a.pause_msg.contains("NOT SAVED"), "{}", a.pause_msg);
        a.draw();
        std::fs::remove_file(&blocker).unwrap();
        press(&mut a, Char('q'));
        assert!(a.quit, "saved, so it quits");
        let own = |a: &App| save::list_slots(dir.path()).into_iter().filter(|s| save::is_auto(s.slot) && s.game == a.game_name && s.label == a.game_name).count();
        assert_eq!(own(&a), 1, "and the game is in its own autosave");
        a.quit = false;
        // quitting writes the autosave
        a.shutdown();
        assert_eq!(own(&a), 1);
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
        assert!(save::list_slots(dir.path()).iter().any(|s| save::is_auto(s.slot) && s.game == a.game_name), "the game is in its autosave");
        assert!(dir.path().join("prefs.txt").exists());
    }

    #[test]
    fn quick_save_waits_off_the_live_display_and_keeps_the_last_requested_instant() {
        let Some((mut a, dir)) = app() else { return };
        let preset = &setup::PRESETS[0];
        let tile = crate::ctx::TileId::containing(preset.lon, preset.lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.date.set("2021-03-10T06:00:00Z");
        a.setup.level.set("0");
        press(&mut a, Enter);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        a.game_mut().unwrap().interactive_camera();
        let slot = save::slot_dir(dir.path(), 1);
        std::fs::create_dir_all(&slot).unwrap();
        let file = std::fs::File::create(slot.join("save.lock")).unwrap();
        file.lock().unwrap();
        let start = std::time::Instant::now();
        for page in [2, 6, 5] {
            press(&mut a, F(page));
            a.update(0.5);
            press(&mut a, F(9));
            assert_eq!(a.game().unwrap().page.number(), page);
        }
        let taken = a.game().unwrap().sim.earth_time();
        a.update(1.0);
        assert!(a.game().unwrap().sim.earth_time() > taken);
        assert!(start.elapsed().as_secs_f64() < 5.0);
        assert!(a.save_job.is_some() && a.queued_quick.is_some());
        assert!(!slot.join("state.bin").exists());
        file.unlock().unwrap();
        a.open_saves(SaveMode::Load, Screen::Game);
        assert_eq!(a.last_slot, Some(1));
        assert_eq!(a.slots.len(), 1);
        assert_eq!(save::load_slot(dir.path(), 1).unwrap().earth, taken);
        assert!(a.save_job.is_none() && a.queued_quick.is_none());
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

    #[test]
    fn the_radio_level_of_the_form_is_the_level_of_the_game_and_a_saved_game_brings_its_own_back() {
        let Some((mut a, dir)) = app() else { return };
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        a.assets.geo.ctx.set_offline(true);
        let start = |a: &mut App, radio: &str| {
            a.open_setup(Screen::Menu);
            a.setup.apply_preset(0);
            a.setup.date.set("2021-03-10 20:42:00");
            a.setup.level.set("0");
            a.setup.radio.set(radio);
            press(a, Enter);
            assert_eq!(a.screen, Screen::Loading);
            wait_for_game(a, 240.0);
            assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        };
        let saved = |slot: u32| save::load_slot(dir.path(), slot).ok().map(|s| s.radio);
        assert_eq!(a.prefs.radio, 1.0);

        // a game starts at the level of the form, the loading screen said so, and a quick save keeps it
        start(&mut a, "0.25");
        assert!(a.job_title.contains("randomness 0.000") && a.job_title.contains("radio level 0.250") && a.job_title.contains("max slope 14"), "{}", a.job_title);
        assert_eq!(a.prefs.radio, 0.25);
        press(&mut a, F(9));
        assert_eq!(saved(1), Some(Some(0.25)));

        // another game at another level is saved in another slot, and the level of a game is what its saves say
        start(&mut a, "1.75");
        assert_eq!(a.prefs.radio, 1.75);
        press(&mut a, F(9));
        assert_eq!((a.last_slot, saved(2)), (Some(2), Some(Some(1.75))));
        assert_eq!(saved(1), Some(Some(0.25)), "the first game keeps its own");

        // a load that is cancelled changes nothing; one that is finished brings the level of that game back
        press(&mut a, Escape);
        press(&mut a, Char('l'));
        a.slot_sel = 1;
        press(&mut a, Enter);
        assert_eq!(a.screen, Screen::Loading);
        assert!(a.job_title.contains("radio level 0.250"), "{}", a.job_title);
        press(&mut a, Escape);
        assert_eq!((a.screen, a.prefs.radio), (Screen::Saves, 1.75));
        press(&mut a, Enter);
        wait_for_game(&mut a, 240.0);
        assert_eq!((a.screen, a.prefs.radio, a.last_slot), (Screen::Game, 0.25, Some(1)));
        assert_eq!(a.setup.radio.text, "1.75", "the form keeps what was typed into it");

        // a save from before the radio level was kept leaves the level of the run as it is
        let mut old = save::load_slot(dir.path(), 2).unwrap();
        old.radio = None;
        a.prefs.radio = 0.5;
        a.begin(Request::Resume(Box::new(old)), "an old save".to_string(), Screen::Saves, None, None);
        wait_for_game(&mut a, 240.0);
        assert_eq!((a.screen, a.prefs.radio), (Screen::Game, 0.5), "{:?}", a.job_error);

        // the autosave of the program's end and the saves screen write the level of the game that runs
        a.shutdown();
        assert_eq!(saved(save::auto_slot(dir.path(), &a.game_name)), Some(Some(0.5)));
        press(&mut a, Escape);
        press(&mut a, Char('s'));
        a.slot_sel = 3;
        press(&mut a, Enter);
        assert_eq!(saved(3), Some(Some(0.5)), "{}", a.save_msg);
        // and the next run's form starts with the last level used
        a.prefs.save(dir.path()).unwrap();
        assert_eq!(Prefs::load(dir.path()).radio, 0.5);
    }

    /// Every game has its own autosave, named after where and when it started and when it was started: "Save and quit" of
    /// one game does not overwrite another's, a game loaded from its autosave or from a manual save goes on with its own,
    /// the old shared autosave (slot 0) still loads and is never written again, and X X in the pause menu quits without
    /// saving.
    #[test]
    fn every_game_keeps_its_own_autosave_and_x_quits_without_saving() {
        let Some((mut a, dir)) = app() else { return };
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        a.assets.geo.ctx.set_offline(true);
        let autos = || save::list_slots(dir.path()).into_iter().filter(|s| save::is_auto(s.slot)).collect::<Vec<_>>();
        let loaded = |a: &mut App| {
            wait_for_game(a, 240.0);
            assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        };
        // game A: a moment of the dates list, with its place
        a.open_setup(Screen::Menu);
        a.setup.apply_when(setup::WHENS.iter().position(|w| w.name == "Curiosity lands").unwrap());
        a.setup.level.set("0");
        press(&mut a, Enter);
        loaded(&mut a);
        let game_a = a.game_name.clone();
        let started = game_a.strip_prefix("Gale crater, Curiosity lands, started ").and_then(|s| s.strip_suffix(" UTC")).unwrap_or_else(|| panic!("{}", game_a));
        assert!(started.len() == 21 && clock::parse_utc(&started[..19]).is_some() && started[19..20] == *"." && started[20..].parse::<u8>().is_ok(), "{}", game_a);
        assert!((clock::parse_utc(&started[..19]).unwrap() - clock::now_unix()).abs() < 300.0, "started now: {}", game_a);
        press(&mut a, Escape);
        press(&mut a, Char('q'));
        assert!(a.quit);
        a.quit = false;
        let first = autos();
        assert_eq!(first.iter().map(|s| (s.slot, s.label.clone(), s.game.clone())).collect::<Vec<_>>(), vec![(save::AUTO_FIRST, game_a.clone(), game_a.clone())]);

        // game B: a typed date; its "Save and quit" leaves A's autosave as it was
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.date.set("2021-03-10 20:42:00");
        a.setup.level.set("0");
        press(&mut a, Enter);
        loaded(&mut a);
        let game_b = a.game_name.clone();
        assert!(game_b.starts_with(&format!("{}, 2021-03-10 20:42:00 UTC, started ", setup::PRESETS[0].name)) && game_b != game_a, "{}", game_b);
        press(&mut a, Escape);
        press(&mut a, Char('q'));
        assert!(a.quit);
        a.quit = false;
        let both = autos();
        assert_eq!(both.len(), 2);
        assert_eq!(both.iter().find(|s| s.slot == save::AUTO_FIRST).map(|s| (s.game.clone(), s.game_time.clone(), s.saved.clone())), Some((game_a.clone(), first[0].game_time.clone(), first[0].saved.clone())), "A's autosave is as A left it");
        assert!(both.iter().any(|s| s.slot == save::AUTO_FIRST + 1 && s.game == game_b));
        a.refresh_slots();
        let rows = screens::save_rows(&a.slots);
        assert!(rows[..2].iter().all(|s| save::is_auto(*s)) && rows[2] == 1, "the load list: both autosaves, then the slots: {:?}", rows);

        // a manual save carries the name of its game
        press(&mut a, Escape);
        press(&mut a, F(9));
        assert_eq!(save::list_slots(dir.path()).into_iter().find(|s| s.slot == 1).map(|s| s.game), Some(game_b.clone()));

        // A loaded from its autosave goes on under its name and with that autosave; F9 does not write into it
        press(&mut a, Escape);
        press(&mut a, Char('l'));
        a.slot_sel = save::AUTO_FIRST as usize;
        press(&mut a, Enter);
        loaded(&mut a);
        assert_eq!((a.game_name.clone(), a.last_slot), (game_a.clone(), None));
        a.shutdown();
        assert_eq!(autos().len(), 2);
        // B loaded from its manual save goes on with B's autosave
        a.load_slot(1, Screen::Menu);
        loaded(&mut a);
        assert_eq!((a.game_name.clone(), a.last_slot), (game_b.clone(), Some(1)));
        assert_eq!(save::auto_slot(dir.path(), &a.game_name), save::AUTO_FIRST + 1);

        // X asks first, another key calls it off, X X quits and the end of the program writes no autosave
        save::delete_slot(dir.path(), save::AUTO_FIRST + 1).unwrap();
        press(&mut a, Escape);
        press(&mut a, Char('x'));
        assert!(!a.quit && a.pause_msg.contains("press X again"), "{}", a.pause_msg);
        press(&mut a, Down);
        assert!(a.pause_msg.is_empty());
        press(&mut a, Char('x'));
        assert!(!a.quit, "Down called it off: this X asks again");
        press(&mut a, Char('x'));
        assert!(a.quit);
        a.quit = false;
        a.shutdown();
        assert_eq!(autos().iter().map(|s| s.game.clone()).collect::<Vec<_>>(), vec![game_a.clone()], "B's autosave was not written, A's stays");

        // the shared autosave of the versions before names: listed, loaded under a new name, never written
        let legacy = save::slot_dir(dir.path(), 0);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::copy(save::slot_dir(dir.path(), save::AUTO_FIRST).join("state.bin"), legacy.join("state.bin")).unwrap();
        let meta = "label=autosave\nsaved=2026-01-01 00:00:00\n";
        std::fs::write(legacy.join("meta.txt"), meta).unwrap();
        a.load_slot(0, Screen::Menu);
        loaded(&mut a);
        assert!(a.game_name != game_a && a.game_name.contains(", started ") && a.last_slot.is_none(), "{}", a.game_name);
        a.shutdown();
        assert_eq!(std::fs::read_to_string(legacy.join("meta.txt")).unwrap(), meta, "slot 0 is not written");
        assert!(autos().iter().any(|s| s.slot > save::AUTO_FIRST && s.game == a.game_name));
    }

    /// No autosave while the game runs unless one is asked for (the AUTOSAVE field of the form, `--autosave`), at least
    /// every 10 minutes of play; then it is written in the background while the game goes on, and a save that ends the
    /// game waits for it and writes the moment of the quit.
    #[test]
    fn the_autosave_runs_only_when_asked_for_in_the_background_while_the_game_goes_on() {
        let Some((mut a, dir)) = app() else { return };
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        a.assets.geo.ctx.set_offline(true);
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.date.set("2021-03-10 20:42:00");
        a.setup.level.set("0");
        assert_eq!(a.setup.autosave.text, "0", "none unless asked for");
        for (typed, ok) in [("5", false), ("9", false), ("10.5", false), ("x", false), ("10", true), ("90", true), ("0", true)] {
            a.setup.autosave.set(typed);
            assert_eq!(a.setup.valid(setup::F_AUTOSAVE), ok, "{}", typed);
        }
        a.setup.autosave.set("5");
        press(&mut a, Enter);
        assert_eq!(a.screen, Screen::Setup, "a game does not start with an autosave every 5 minutes: {}", a.setup.message);
        a.setup.autosave.set("0");
        press(&mut a, Enter);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        let auto = |a: &App| save::list_slots(dir.path()).into_iter().find(|s| save::is_auto(s.slot) && s.game == a.game_name);
        let play = |a: &mut App, s: f64| {
            a.game_mut().unwrap().play_t += s;
            a.update(0.05);
        };
        play(&mut a, 3.0 * 3600.0);
        assert!(a.save_job.is_none() && auto(&a).is_none(), "three hours of play and no autosave");
        // every ten minutes (as --autosave 10 has it): while another program holds the slot, the autosave waits for it
        // and the game goes on
        a.set_autosave_minutes(10);
        assert_eq!(a.setup.autosave.text, "10", "the form says so");
        let slot_dir = save::slot_dir(dir.path(), save::auto_slot(dir.path(), &a.game_name));
        std::fs::create_dir_all(&slot_dir).unwrap();
        let other = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(slot_dir.join("save.lock")).unwrap();
        other.lock().unwrap();
        play(&mut a, 1.0);
        let taken = clock::format_utc(a.game().unwrap().sim.earth_time());
        assert!(a.save_job.is_some(), "an autosave is on its way");
        let t0 = std::time::Instant::now();
        for _ in 0..10 {
            a.update(0.1);
        }
        assert!(t0.elapsed().as_secs_f64() < 5.0 && a.save_job.is_some() && auto(&a).is_none(), "the game goes on while it waits: {:?}", t0.elapsed());
        other.unlock().unwrap();
        while a.save_job.is_some() && t0.elapsed().as_secs_f64() < 30.0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            a.update(0.0);
        }
        let first = auto(&a).expect("the autosave is written");
        assert_eq!(first.game_time, taken, "the moment it was taken, not the one it was written");
        assert!(clock::format_utc(a.game().unwrap().sim.earth_time()) > taken, "the game went on meanwhile");
        // the next one ten minutes of play later, not before
        play(&mut a, 9.0 * 60.0);
        assert!(a.save_job.is_none());
        play(&mut a, 61.0);
        assert!(a.save_job.is_some(), "ten minutes of play later");
        while a.save_job.is_some() && t0.elapsed().as_secs_f64() < 60.0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            a.update(0.0);
        }
        // a save that ends the game waits for the autosave on its way (held up by another program for a while) and then
        // writes the moment of the quit
        let other = std::fs::OpenOptions::new().read(true).write(true).open(slot_dir.join("save.lock")).unwrap();
        other.lock().unwrap();
        play(&mut a, 10.0 * 60.0);
        assert!(a.save_job.is_some());
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(700));
            other.unlock().unwrap();
        });
        a.update(0.5);
        let now = clock::format_utc(a.game().unwrap().sim.earth_time());
        press(&mut a, Escape);
        press(&mut a, Char('q'));
        release.join().unwrap();
        assert!(a.quit && a.save_job.is_none(), "{}", a.pause_msg);
        assert_eq!(auto(&a).map(|s| s.game_time), Some(now));
    }

    /// An app with a game running at Gale, or `None` when the data or the Gale tile is not on this computer.
    fn gale_app(level: &str) -> Option<(App, tempdir::Dir)> {
        gale_app_at(level, "2021-03-10 20:42:00")
    }

    /// `gale_app` at another moment (the date field of the form).
    fn gale_app_at(level: &str, date: &str) -> Option<(App, tempdir::Dir)> {
        let (mut a, dir) = app()?;
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return None;
        }
        a.assets.geo.ctx.set_offline(true);
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.date.set(date);
        a.setup.level.set(level);
        press(&mut a, Enter);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        Some((a, dir))
    }

    fn click_row(a: &mut App, list: u16, row: usize, button: u8) {
        a.draw();
        let hit = a.ui.hits.iter().find(|h| h.act == Act::Row(list, row)).copied().expect("the row is on the page");
        a.handle(Ev::Click { x: hit.rect.x + hit.rect.w / 2, y: hit.rect.y + hit.rect.h / 2, button });
    }

    #[test]
    fn the_sound_keys_work_on_every_screen_but_the_new_game_form() {
        let Some((mut a, dir)) = app() else { return };
        a.prefs.volume = 0.7;
        press(&mut a, Char(','));
        assert_eq!(a.prefs.volume, 0.69, "a comma is a percent quieter");
        assert_eq!(a.notice.as_ref().map(|n| n.0.as_str()), Some("volume 69 %"), "and the menu says so");
        press(&mut a, Char('.'));
        press(&mut a, Char('.'));
        assert_eq!(a.prefs.volume, 0.71, "a full stop is a percent louder");
        a.handle(Ev::Key(Char('.'), Mods::SHIFT));
        assert_eq!(a.prefs.volume, 0.76, "with Shift five percents at a time");
        a.handle(Ev::Key(Char(','), Mods::SHIFT));
        assert_eq!(a.prefs.volume, 0.71);
        a.handle(Ev::Key(Char(','), Mods::CTRL));
        assert_eq!(a.prefs.volume, 0.709, "with Ctrl a tenth of a percent");
        assert_eq!(a.notice.as_ref().map(|n| n.0.as_str()), Some("volume 70.9 %"));
        assert_eq!(Prefs::load(dir.path()).volume, 0.709, "the volume is remembered");
        // the slash mutes, and a louder volume ends the mute
        press(&mut a, Char('/'));
        assert!(a.prefs.muted);
        assert_eq!(a.notice.as_ref().map(|n| n.0.as_str()), Some("sound muted: / switches it on"));
        press(&mut a, Char('.'));
        assert!(!a.prefs.muted && a.prefs.volume == 0.719);
        press(&mut a, Char('/'));
        press(&mut a, Char('/'));
        assert!(!a.prefs.muted, "the slash is a switch");

        // the same keys on the other screens
        press(&mut a, Char('h'));
        assert_eq!(a.screen, Screen::Help);
        press(&mut a, Char(','));
        assert_eq!((a.screen, a.prefs.volume), (Screen::Help, 0.709), "on the help");
        press(&mut a, Escape);
        a.open_saves_screen(SaveMode::Load, Screen::Menu);
        press(&mut a, Char('.'));
        assert_eq!((a.screen, a.prefs.volume), (Screen::Saves, 0.719), "on the saved games");
        press(&mut a, Escape);

        // on the form of a new game they are text for the fields
        press(&mut a, Char('n'));
        assert_eq!(a.screen, Screen::Setup);
        for k in [',', '.', '/'] {
            press(&mut a, Char(k));
        }
        assert_eq!((a.prefs.volume, a.prefs.muted), (0.719, false), "a form is typed into");
        press(&mut a, Escape);

        // with --no-sound there is no sound to change: it is said, and nothing is written
        a.prefs.no_sound = true;
        std::fs::remove_file(dir.path().join("prefs.txt")).unwrap();
        press(&mut a, Char('.'));
        press(&mut a, Char('/'));
        assert_eq!((a.prefs.volume, a.prefs.muted), (0.719, false));
        assert!(a.notice.as_ref().is_some_and(|n| n.0.contains("--no-sound")), "{:?}", a.notice);
        assert!(!dir.path().join("prefs.txt").exists());
    }

    #[test]
    fn each_vehicle_has_its_own_units_and_ctrl_o_or_its_button_shares_the_views_which_the_preferences_remember() {
        let Some((mut a, dir)) = gale_app("0") else { return };
        a.update(0.2);
        // F2 on the rover: imperial units
        press(&mut a, F(2));
        press(&mut a, Char('s'));
        let rover = a.prefs.units.to_text();
        // LMO starts with them and gets its own
        press(&mut a, Char('o'));
        assert_eq!(a.game().unwrap().vehicle, Node::Lmo);
        assert_eq!(a.prefs.units.to_text(), rover);
        press(&mut a, Char('s'));
        let lmo = a.prefs.units.to_text();
        assert_ne!(lmo, rover);
        press(&mut a, Char('o'));
        press(&mut a, Char('o'));
        assert_eq!(a.game().unwrap().vehicle, Node::Rover);
        assert_eq!(a.prefs.units.to_text(), rover, "the rover's own units again");
        assert_eq!(Prefs::load(dir.path()).units.to_text(), rover, "the preferences on disk hold those on show");
        // the button of Ctrl+O on the camera page shares the views, and it is remembered
        press(&mut a, F(1));
        a.update(0.05);
        a.draw();
        let share = a.ui.hits.iter().find(|h| h.act == Act::Key(Char('o'), Mods::CTRL)).copied().expect("the camera page has a button for Ctrl+O");
        a.handle(Ev::Click { x: share.rect.x + share.rect.w / 2, y: share.rect.y + share.rect.h / 2, button: 1 });
        assert!(a.prefs.share_vehicles && a.game().unwrap().shared_views);
        assert!(Prefs::load(dir.path()).share_vehicles);
        assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("views shared")));
        press(&mut a, Char('o'));
        assert_eq!((a.game().unwrap().vehicle, a.prefs.units.to_text()), (Node::Lmo, rover.clone()), "shared: the rover's units go along");
        // Ctrl+O again: apart, LMO has its own back
        a.handle(Ev::Key(Char('o'), Mods::CTRL));
        assert!(!a.prefs.share_vehicles && !a.game().unwrap().shared_views);
        assert_eq!(a.prefs.units.to_text(), lmo);
        assert!(!Prefs::load(dir.path()).share_vehicles);
        // a game put on the console takes the remembered setting
        a.prefs.share_vehicles = true;
        save::save_slot(&a.game().unwrap().sim, 1.0, dir.path(), 1, "shared").unwrap();
        let st = save::load_slot(dir.path(), 1).unwrap();
        let loaded = crate::session::load_blocking(a.assets.clone(), crate::session::Request::Resume(Box::new(st))).expect("the game loads");
        a.install_game(loaded);
        assert!(a.game().unwrap().shared_views);
    }

    #[test]
    fn no_key_is_hidden_every_key_has_a_button_a_row_or_a_drag_on_some_screen_for_every_vehicle() {
        let Some((mut a, _dir)) = gale_app("0") else { return };
        a.update(0.2);
        let mut cands: Vec<Key> = ('a'..='z').chain('0'..='9').chain("+-=_[];'\\`,./".chars()).map(Char).collect();
        cands.extend([Up, Down, Left, Right, PageUp, PageDown, Home, End, Tab, Enter, Backspace, Delete, Space]);
        // a key that does what a button labelled with another key does, on that page
        let aliases = [
            (Page::Camera, Char('='), Char('+')),
            (Page::Camera, Char('_'), Char('-')),
            (Page::Camera, PageUp, Char('+')),
            (Page::Camera, PageDown, Char('-')),
            (Page::Camera, Home, Char('h')),
            (Page::Camera, Tab, Char('1')),
            (Page::Map, Char('='), Char('+')),
            (Page::Map, Char('_'), Char('-')),
            (Page::Map, PageUp, Char('+')),
            (Page::Map, PageDown, Char('-')),
            (Page::Map, Home, Char('c')),
            (Page::Map, Tab, Char('1')),
            (Page::Map, Char('l'), Char('1')),
            (Page::Map, Char('x'), Delete),
            (Page::Charts, Char('='), Char('+')),
            (Page::Charts, Char('_'), Char('-')),
        ];
        // keys that move a selection or a view that the mouse moves by itself: a click on a row, a drag, the wheel
        let pointer = [Up, Down, Left, Right, PageUp, PageDown, Home, End, Enter, Space];
        // a command in the table, so that its rows are there to click
        a.game_mut().unwrap().send_stop().unwrap();
        // the buttons of every vehicle: on an orbiter the rover's own keys (W, D, A, the commands) only say it is a viewer
        let mut everywhere: Vec<Key> = Vec::new();
        for vehicle in [Node::Rover, Node::Lmo, Node::Mpo] {
            while a.game().unwrap().vehicle != vehicle {
                press(&mut a, Char('o'));
            }
            let mut pages = Vec::new();
            for n in 1..=8u8 {
                press(&mut a, F(n));
                a.update(0.05);
                a.draw();
                let page = a.game().unwrap().page;
                let hits: Vec<Act> = a.ui.hits.iter().map(|h| h.act).collect();
                everywhere.extend(hits.iter().filter_map(|h| if let Act::Key(k, _) = h { Some(*k) } else { None }));
                pages.push((page, hits));
            }
            // the top bar on every page: the vehicle on show is a framed button (its clock), O turns to the next one
            let clock = format!("{} {}", vehicle.short(), utc(a.game().unwrap().view_time()));
            let r = vehicle_button(&clock);
            assert!(a.ui.hits.iter().any(|h| h.rect == r && h.act == Act::Key(Char('o'), Mods::NONE)), "{:?}: the vehicle clock is a button", vehicle);
            assert_eq!(a.canvas.get(r.x, r.y + r.h / 2), pal::BORDER, "{:?}: the vehicle button has a frame", vehicle);
            // the camera page has the vehicle buttons on every vehicle, the next and the previous one
            let camera = &pages.iter().find(|(p, _)| *p == Page::Camera).unwrap().1;
            for m in [Mods::NONE, Mods::SHIFT] {
                assert!(camera.contains(&Act::Key(Char('o'), m)), "{:?}: the camera page has a button for O {:?}", vehicle, m);
            }
            for (page, hits) in &pages {
                let pointing = hits.iter().any(|h| matches!(h, Act::Row(..) | Act::Area(_)));
                for &k in &cands {
                    a.game_mut().unwrap().page = *page;
                    a.modal = Modal::None;
                    a.screen = Screen::Game;
                    let before = a.game().unwrap().vehicle;
                    if !a.page_key(k, Mods::NONE) {
                        continue;
                    }
                    a.modal = Modal::None;
                    a.screen = Screen::Game;
                    assert_eq!(a.game().unwrap().vehicle, before);
                    let shown = everywhere.contains(&k)
                        || aliases.iter().any(|&(p, key, to)| p == *page && key == k && everywhere.contains(&to))
                        || (pointing && pointer.contains(&k));
                    assert!(shown, "{:?} on {:?}: {:?} works but no screen shows it (no button, row or drag)", vehicle, page, k);
                }
            }
        }
        // the keys of the app itself: Esc, P, the volume, F12, R and E have buttons; F9, F10 and F11 are rows of a menu
        let rover_pages = [F(1), F(5), F(8)];
        let mut all = Vec::new();
        for f in rover_pages {
            press(&mut a, f);
            a.update(0.05);
            a.draw();
            all.extend(a.ui.hits.iter().filter_map(|h| if let Act::Key(k, _) = h.act { Some(k) } else { None }));
        }
        for k in [Escape, Char('p'), Char(','), Char('.'), Char('/'), F(12), Char('r'), Char('e'), Char('o')] {
            assert!(all.contains(&k), "{:?} has a button", k);
        }
        assert!(setting_text(&a.prefs, 1.0, 30.0, ROW_FULLSCREEN).0.contains("F11"));
        assert!(setting_text(&a.prefs, 1.0, 30.0, ROW_SAVE).1.contains("F9"));
        assert!(PAUSE_ITEMS.iter().any(|i| i.label.contains("HELP")), "F10 is the menu's HELP");
    }

    #[test]
    fn the_console_can_be_run_with_the_mouse_and_every_button_of_a_page_is_a_key_that_page_handles() {
        let Some((mut a, dir)) = gale_app("0") else { return };
        a.update(0.2);
        // the top bar stands for the keys that have no page: volume, pause, screenshot, menu
        a.prefs.volume = 0.7;
        assert!(click_key(&mut a, Char(',')) && a.prefs.volume == 0.69);
        assert!(click_key(&mut a, Char('.')) && a.prefs.volume == 0.7);
        assert!(click_key(&mut a, Char('/')) && a.prefs.muted, "the volume readout mutes");
        assert!(click_key(&mut a, Char('.')) && !a.prefs.muted && a.prefs.volume == 0.71, "a louder volume ends the mute");
        assert!(click_key(&mut a, Char('p')) && a.user_pause);
        let t = a.game().unwrap().sim.earth_time();
        a.update(1.0);
        assert_eq!(a.game().unwrap().sim.earth_time(), t, "paused with the button");
        assert!(click_key(&mut a, Char('p')) && !a.user_pause);
        assert!(click_key(&mut a, F(12)));
        assert!(std::fs::read_dir(dir.path().join("shots")).is_ok_and(|rd| rd.count() == 1), "the screenshot button writes a picture");
        assert!(click_key(&mut a, Escape) && a.modal == Modal::Pause, "the menu button opens the pause menu");
        press(&mut a, Escape);
        // the vehicle's clock in the top bar turns to the next vehicle, Shift+O back
        assert!(click_key(&mut a, Char('o')) && a.game().unwrap().vehicle == Node::Lmo, "the clock of the vehicle turns to the next one");
        a.handle(Ev::Key(Char('o'), Mods::SHIFT));
        assert_eq!(a.game().unwrap().vehicle, Node::Rover);

        // every button of every page is a key the page handles (the tabs and the top bar belong to the app)
        for n in 1..=8u8 {
            press(&mut a, F(n));
            a.update(0.05);
            a.draw();
            let page = a.game().unwrap().page;
            let buttons: Vec<(Key, Mods)> = a.ui.hits.iter().filter_map(|h| if let Act::Key(k, m) = h.act { Some((k, m)) } else { None }).collect();
            for (k, m) in buttons {
                if matches!(k, F(_) | Escape | Char('p' | ',' | '.' | '/' | 'r' | 'e' | 'o')) {
                    continue;
                }
                a.game_mut().unwrap().page = page;
                assert!(a.page_key(k, m), "{:?}: the button for {:?} {:?} does nothing", page, k, m);
            }
        }
        // the reductor button was one of them: normal driving again, with the waypoints of a normal plan
        if a.game().unwrap().sim.gear_commanded() {
            a.game_mut().unwrap().sim.send_gear(false).unwrap();
        }
        // the keys that were once for the keyboard only have their buttons
        for (page, key, mods) in [(Page::Camera, Char('b'), Mods::NONE), (Page::Camera, Char('k'), Mods::SHIFT), (Page::Charts, Char('u'), Mods::NONE), (Page::Charts, Home, Mods::NONE), (Page::Map, Char('w'), Mods::NONE)] {
            press(&mut a, F(page.number()));
            a.update(0.05);
            a.draw();
            assert!(a.ui.hits.iter().any(|h| h.act == Act::Key(key, mods)), "{:?} has a button for {:?} {:?}", page, key, mods);
        }

        // the keyboard's way to what a click does on the map: the arrow keys move it, W puts a waypoint at its middle
        press(&mut a, F(3));
        a.update(0.05);
        a.draw();
        let g = a.game_mut().unwrap();
        g.plan.clear();
        g.map.centre = None;
        g.map.set_preset(4);
        press(&mut a, Char('w'));
        assert!(a.game().unwrap().plan.is_empty(), "a map that follows the rover has no middle to point at");
        assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("move the map first")), "{:?}", a.game().unwrap().toast_text());
        press(&mut a, Right);
        a.draw();
        let centre = a.game().unwrap().map.centre.expect("an arrow key moves the map");
        press(&mut a, Char('w'));
        let plan = a.game().unwrap().plan.clone();
        assert_eq!(plan.len(), 1, "{:?}", a.game().unwrap().toast_text());
        assert!((plan[0].0 - centre.0).abs() < 1e-9 && (plan[0].1 - centre.1).abs() < 1e-9, "{:?} {:?}", plan, centre);
        assert!(click_key(&mut a, Char('w')), "the button");
        assert_eq!(a.game().unwrap().plan.len(), 2);

        // the cross and W agree: a global map has no middle to move, and a map round a pole has its middle where it was put
        let g = a.game_mut().unwrap();
        g.plan.clear();
        g.map.set_extent(0.0);
        g.map.centre = None;
        press(&mut a, Right);
        assert!(a.game().unwrap().map.centre.is_none(), "a global map has nothing to move");
        a.game_mut().unwrap().map.centre = Some((90.0, 0.0));
        press(&mut a, Char('w'));
        assert!(a.game().unwrap().plan.is_empty(), "no cross on a global map, so no waypoint at it");
        assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("zoom in first")), "{:?}", a.game().unwrap().toast_text());
        let g = a.game_mut().unwrap();
        g.map.set_preset(4);
        g.map.centre = Some((137.0, 90.0));
        g.plan = vec![(137.0, 80.0)];
        press(&mut a, Char('w'));
        assert_eq!(a.game().unwrap().plan.last(), Some(&(137.0, 90.0)), "a map round a pole has its cross at the pole itself");
        // a polar map's middle is a place that W can name wherever it is: 3 km from the pole, on the other side
        let g = a.game_mut().unwrap();
        g.plan = vec![(-43.0, 89.0)];
        g.map.centre = Some((-43.0, 89.95));
        press(&mut a, Char('w'));
        assert_eq!(a.game().unwrap().plan.last(), Some(&(-43.0, 89.95)), "{:?}", a.game().unwrap().toast_text());
    }

    #[test]
    fn a_single_physical_pixel_can_steer_the_fullscreen_camera() {
        let Some((mut a, _dir)) = gale_app("0") else { return };
        a.update(0.2);
        a.draw();
        let pointer = |x, y| crate::gl::Gl::window_to_picture_f(W, H, 2880, 1800, x, y).unwrap();
        let start = a.game().unwrap().cam;
        a.pointer(pointer(1440, 900), Some(1));
        for n in [1, 2, 3, 5, 10, 4, 1, 0] {
            a.pointer(pointer(1440 + n, 900 + n), None);
            let cam = a.game().unwrap().cam;
            let turn = start.fov * n as f64 / 2048.0;
            assert!(crate::util::wrap180(cam.az - start.az + turn).abs() < 1e-8);
            assert!((cam.el - start.el - turn).abs() < 1e-8);
        }
        a.handle(Ev::Release { x: 400, y: 300, button: 1 });
        a.pointer(pointer(1400, 810), None);
        let cam = a.game().unwrap().cam;
        assert!(crate::util::wrap180(cam.az - start.az).abs() < 1e-8);
        assert!((cam.el - start.el).abs() < 1e-8);

        press(&mut a, F(3));
        a.draw();
        a.pointer((200.99, 150.25), Some(1));
        assert_eq!(a.game().unwrap().map.drag_from, Some((200, 150)));
        a.pointer((201.99, 151.9), None);
        assert_eq!(a.ui.mouse, (201, 151));
        assert!(!a.game().unwrap().map.drag_moved);
    }

    #[test]
    fn the_map_page_pans_and_points_across_a_pole_and_the_antimeridian_with_the_keys_and_the_mouse() {
        use crate::mappage::MAP;
        let Some((mut a, _dir)) = gale_app("0") else { return };
        let place = |a: &App| a.game().unwrap().map.centre.expect("the map was moved");
        press(&mut a, F(3));
        a.update(0.05);
        let g = a.game_mut().unwrap();
        g.plan.clear();
        g.map.set_extent(2000.0);
        g.map.centre = Some((20.0, 89.0));
        a.draw();
        let view = a.game().unwrap().map.last.expect("the map was drawn");
        assert_eq!(view.pole, 1.0, "a map this near the pole is round it");
        let quarter = 0.25 * view.h as f64 / view.ppd;

        // Shift+Up moves the middle by a quarter of the map's height: over the pole, which puts it on the opposite meridian
        a.handle(Ev::Key(Up, Mods::SHIFT));
        let (lon, lat) = place(&a);
        assert!((lon + 160.0).abs() < 1e-6 && (lat - (90.0 - (quarter - 1.0))).abs() < 1e-6, "{:?}", (lon, lat));
        a.draw();
        assert_eq!(a.game().unwrap().map.last.unwrap().pole, 1.0, "and the map is still round the pole");
        a.handle(Ev::Key(Down, Mods::SHIFT));
        let (lon, lat) = place(&a);
        assert!((lon - 20.0).abs() < 1e-6 && (lat - 89.0).abs() < 1e-6, "Shift+Down takes it back: {:?}", (lon, lat));

        // a drag does the same: the map is pulled down the screen by 200 pixels, so its middle moves up by as many
        let (x, y) = (MAP.x + MAP.w / 2, MAP.y + MAP.h / 2);
        a.handle(Ev::Click { x, y, button: 1 });
        for n in 1..=4 {
            a.handle(Ev::Move { x, y: y + 50 * n });
        }
        a.handle(Ev::Release { x, y: y + 200, button: 1 });
        let (lon, lat) = place(&a);
        assert!((lon + 160.0).abs() < 1e-6 && (lat - (90.0 - (200.0 / view.ppd - 1.0))).abs() < 1e-6, "{:?}", (lon, lat));
        assert!(a.game().unwrap().plan.is_empty(), "a drag is not a click");

        // a click on the pole is a waypoint at the pole (the plan starts within the 2000 km that a waypoint may be from the one
        // before it), and a click beyond it is the place that is under the mouse
        a.game_mut().unwrap().plan = vec![(-160.0, 80.0)];
        a.draw();
        let view = a.game().unwrap().map.last.unwrap();
        let (px, py) = view.to_px(0.0, 90.0);
        let click = |a: &mut App, x: i32, y: i32| {
            a.handle(Ev::Click { x, y, button: 1 });
            a.handle(Ev::Release { x, y, button: 1 });
        };
        click(&mut a, MAP.x + px.round() as i32, MAP.y + py.round() as i32);
        let plan = a.game().unwrap().plan.clone();
        assert_eq!(plan.len(), 2, "{:?}", a.game().unwrap().toast_text());
        assert!(plan[1].1 > 89.9, "the pole: {:?}", plan);
        let (x, y) = (MAP.x + px.round() as i32, MAP.y + py.round() as i32 - 25);
        click(&mut a, x, y);
        let w = *a.game().unwrap().plan.last().unwrap();
        let (qx, qy) = view.to_px(w.0, w.1);
        assert!((qx + MAP.x as f64 - (x as f64 + 0.5)).abs() < 1e-3 && (qy + MAP.y as f64 - (y as f64 + 0.5)).abs() < 1e-3, "{:?} was clicked at {:?}", w, (x, y));
        assert!(w.1 < 90.0 && w.1 > 88.0, "{:?}", w);

        // across the antimeridian of a map that is not round a pole: the middle comes out on the other side, on the same parallel
        let g = a.game_mut().unwrap();
        g.plan = vec![(-178.0, 40.0)];
        g.map.set_extent(500.0);
        g.map.centre = Some((179.9, 40.0));
        a.draw();
        assert_eq!(a.game().unwrap().map.last.unwrap().pole, 0.0);
        a.handle(Ev::Key(Right, Mods::SHIFT));
        let (lon, lat) = place(&a);
        assert!(lon < -170.0 && (lat - 40.0).abs() < 1e-6, "{:?}", (lon, lat));
        a.draw();
        let (x, y) = (MAP.x + MAP.w / 2, MAP.y + MAP.h / 2);
        click(&mut a, x, y);
        let w = *a.game().unwrap().plan.last().expect("a click on the map adds a waypoint");
        assert!((-180.0..-170.0).contains(&w.0) && (w.0 - lon).abs() < 0.1 && (w.1 - 40.0).abs() < 0.1, "{:?} at the middle {:?}", w, (lon, lat));
    }

    #[test]
    fn the_panic_key_and_button_work_on_every_page_and_a_slope_stop_puts_the_button_on_every_page() {
        use crate::sim::{CmdEvent, CmdKind, CmdState, Stamped};
        let Some((mut a, _dir)) = gale_app("0") else { return };
        a.update(0.2);
        assert!(a.game().unwrap().sim.blackout().is_none(), "the test needs an uplink");
        let panic_buttons = |a: &mut App, n: u8| {
            press(a, F(n));
            a.update(0.05);
            a.draw();
            a.ui.hits.iter().filter(|h| h.act == Act::Key(Char('r'), Mods::NONE)).count()
        };
        let last = |a: &App| a.game().unwrap().sim.cmds.last().map(|c| c.kind.clone());

        // nothing has stopped the rover: no banner, only the Commands page (F5) has its own button
        for n in 1..=8u8 {
            assert_eq!(panic_buttons(&mut a, n), usize::from(n == 5), "F{}", n);
        }
        // R is the panic key of every page, and a recovery can be sent whenever the operator wants
        for n in 1..=8u8 {
            press(&mut a, F(n));
            let before = a.game().unwrap().sim.cmds.len();
            press(&mut a, Char('r'));
            assert_eq!(a.game().unwrap().sim.cmds.len(), before + 1, "F{}", n);
            assert!(matches!(last(&a), Some(CmdKind::Recover { plan: None })), "F{}", n);
            let toast = a.game().unwrap().toast_text().map(String::from);
            assert!(toast.as_deref().is_some_and(|t| t.starts_with("RECOVER #")), "F{}: {:?}", n, toast);
        }

        // a slope stopped the rover and Earth has heard of it: the red banner with the button is on every page, and it does what R does
        let g = a.game_mut().unwrap();
        let id = g.sim.send_drive(vec![(137.45, -4.59)], 1.0).unwrap();
        let (e, i) = (g.sim.earth_time(), g.sim.cmds.iter().position(|c| c.id == id).unwrap());
        g.sim.cmds[i].events.push(Stamped { t: e, known: e, v: CmdEvent::State(CmdState::Aborted("WHEELS SLIPPING ON 20\u{b0} SLOPE (LIMIT 14\u{b0})".into())) });
        assert!(g.sim.slope_fault_known());
        for n in 1..=8u8 {
            assert_eq!(panic_buttons(&mut a, n), 1 + usize::from(n == 5), "F{}: the banner (and the page's own button)", n);
        }
        press(&mut a, F(1));
        let before = a.game().unwrap().sim.cmds.len();
        assert!(click_key(&mut a, Char('r')));
        assert_eq!(a.game().unwrap().sim.cmds.len(), before + 1);
        assert!(matches!(last(&a), Some(CmdKind::Recover { plan: None })));
        assert!(!a.game().unwrap().sim.slope_fault_known(), "the recovery is the newest command now");
        assert_eq!(panic_buttons(&mut a, 1), 0, "so the banner is gone");

        // T is the reductor on the pages that take commands, and the button of the Commands page is the same key
        for (n, low) in [(1u8, true), (3, false), (5, true)] {
            press(&mut a, F(n));
            press(&mut a, Char('t'));
            assert_eq!(a.game().unwrap().sim.gear_commanded(), low, "F{}", n);
            assert!(matches!(last(&a), Some(CmdKind::Gear { low: l }) if l == low), "F{}", n);
        }
        assert!(click_key(&mut a, Char('t')) && !a.game().unwrap().sim.gear_commanded(), "the button leaves it");
    }

    #[test]
    fn every_page_repaints_every_pixel_so_that_nothing_stale_shows_between_its_parts() {
        const STALE: crate::gfx::Color = crate::gfx::rgb(250, 3, 251);
        let Some((mut a, _dir)) = gale_app("0") else { return };
        for n in 1..=8u8 {
            press(&mut a, F(n));
            a.update(0.05);
            a.canvas.clear(STALE);
            a.draw();
            let rows: Vec<i32> = (0..H as i32).filter(|&y| (0..W as i32).any(|x| a.canvas.get(x, y) == STALE)).collect();
            assert!(rows.is_empty(), "F{}: the rows {:?} keep what an earlier screen left there", n, rows);
        }
    }

    #[test]
    fn the_rows_of_the_system_page_stay_inside_their_panels() {
        use crate::pages::CONTENT_Y;
        use crate::sim::{CmdEvent, CmdState, Stamped};
        let Some((mut a, _dir)) = gale_app("0") else { return };
        press(&mut a, F(6));
        a.update(0.05);
        a.draw();
        // the five panels of the page: nothing may be written over the line along the bottom of any of them
        for (x, y, w, h) in [(4, 4, 392, 168), (400, 4, 396, 168), (4, 178, 392, 166), (400, 178, 396, 166), (4, 350, 792, 164)] {
            let line = CONTENT_Y + y + h - 1;
            for px in x..x + w {
                assert_eq!(a.canvas.get(px, line), pal::BORDER, "the panel at ({}, {}) has something over its bottom line at x = {}", x, y, px);
            }
        }
        // and it also holds in the low range, whose row is the longest one
        let g = a.game_mut().unwrap();
        let id = g.sim.send_gear(true).unwrap();
        let (e, i) = (g.sim.earth_time(), g.sim.cmds.iter().position(|c| c.id == id).unwrap());
        g.sim.cmds[i].events.push(Stamped { t: e, known: e, v: CmdEvent::State(CmdState::Completed) });
        assert!(g.sim.gear_known(e), "Earth knows the rover is in the low range");
        a.draw();
        for px in 4..396 {
            assert_eq!(a.canvas.get(px, CONTENT_Y + 178 + 166 - 1), pal::BORDER, "x = {}", px);
        }
    }

    #[test]
    fn a_chart_of_fourteen_months_is_drawn_whole_in_good_time_and_its_window_goes_back_to_any_moment_typed() {
        use crate::charts::visible_span;
        use crate::telemetry::{ch, SAMPLE_PERIOD};
        let Some((mut a, _dir)) = gale_app("0") else { return };
        press(&mut a, F(4));
        // fourteen months of readings before the two hours the game starts with: the temperature of the air is the day of
        // the history (0, 1, 2, ...)
        let n = (14.0 * 30.44 * 86400.0 / SAMPLE_PERIOD) as usize;
        let (first, last) = {
            let g = a.game_mut().unwrap();
            let h = &mut g.sim.history;
            let oldest = h[0].clone();
            let mut older: Vec<_> = (0..n)
                .map(|k| {
                    let mut s = oldest.clone();
                    s.t = oldest.t - (n - k) as f64 * SAMPLE_PERIOD;
                    s.known = s.t + 800.0;
                    s.v[ch::AIR_TEMP] = (k as f64 * SAMPLE_PERIOD / 86400.0).floor() as f32;
                    s
                })
                .collect();
            older.append(h);
            *h = older;
            g.chart.sel = ch::AIR_TEMP;
            (h[0].t, g.sim.history_visible().last().unwrap().t)
        };
        press(&mut a, Char('7'));
        let timed = |a: &mut App| {
            let t0 = std::time::Instant::now();
            a.draw();
            t0.elapsed().as_secs_f64() * 1000.0
        };
        // the first draw goes over every sample, the next ones draw what it gathered
        let (ms, again) = (timed(&mut a), timed(&mut a));
        let (w0, w1, ..) = visible_span(a.game().unwrap()).unwrap();
        eprintln!("the whole history ({} samples, {:.0} days) drawn in {:.0} ms, then in {:.1} ms", a.game().unwrap().sim.history_visible().len(), (last - first) / 86400.0, ms, again);
        assert!((w0 - first).abs() < 1.0 && (w1 - last).abs() < 1.0, "All shows the whole history: {} {} of {} {}", w0, w1, first, last);
        assert!(ms < 1500.0 && again < 50.0, "{:.0} ms, then {:.1} ms", ms, again);
        let readings = |a: &App, w0: f64, w1: f64| crate::charts::samples(a.game().unwrap(), ch::AIR_TEMP, w0, w1).iter().filter(|p| p.1.is_finite()).count();
        let drawn_n = |a: &App| a.game().unwrap().chart_cache.as_ref().map(|c| c.drawn());
        assert_eq!(drawn_n(&a), Some(readings(&a, w0, w1)));
        // the curve: the pixel columns of the plot that have some of it
        let plot = crate::charts::PLOT;
        let drawn = |a: &App| (plot.x + 2..plot.right() - 2).filter(|&x| (plot.y + 2..plot.bottom() - 2).any(|y| a.canvas.get(x, y) == pal::GREEN)).count() as f64 / (plot.w - 4) as f64;
        assert!(drawn(&a) > 0.97, "the whole plot has the curve: {:.2}", drawn(&a));
        // a day 100 days back, typed: the window ends where it was asked to, and the newest samples do not move it
        press(&mut a, Char('e'));
        type_text(&mut a, "1440");
        press(&mut a, Tab);
        type_text(&mut a, "100");
        press(&mut a, Enter);
        assert_eq!(a.modal, Modal::None, "{:?}", a.entry.as_ref().and_then(|e| e.error.clone()));
        a.draw();
        let (w0, w1, ..) = visible_span(a.game().unwrap()).unwrap();
        assert!((last - 100.0 * 86400.0 - w1).abs() < 1.0 && (w1 - w0 - 86400.0).abs() < 1e-6, "a day ending 100 days back: {} {} (newest {})", w0, w1, last);
        assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("chart window 1d 00h, ending 100d 00h back")), "{:?}", a.game().unwrap().toast_text());
        assert!(drawn(&a) > 0.97, "that day is drawn across the plot: {:.2}", drawn(&a));
        let days: Vec<f64> = crate::charts::samples(a.game().unwrap(), ch::AIR_TEMP, w0, w1).iter().map(|p| p.1).collect();
        let day = ((w1 - first) / 86400.0).floor();
        assert!(days.iter().all(|d| *d == day || *d == day - 1.0) && days.len() >= 8640, "the readings of those days: {:?}", (days.first(), days.last(), days.len()));
        assert_eq!(drawn_n(&a), Some(days.len()), "the chart drew that day, not what it drew before");
        // the dialog shows the window as it is now
        press(&mut a, Char('e'));
        let typed: Vec<String> = a.entry.as_ref().unwrap().fields.iter().map(|f| f.text.text.clone()).collect();
        assert_eq!(typed, ["1440", "100"]);
        press(&mut a, Escape);
        // Home goes to the oldest day, typed further back than the history also is the oldest
        press(&mut a, Char('e'));
        press(&mut a, Tab);
        type_text(&mut a, "427");
        press(&mut a, Enter);
        a.draw();
        let (w0, w1, ..) = visible_span(a.game().unwrap()).unwrap();
        assert!((w0 - first).abs() < 1.0, "the oldest day: {} vs {}", w0, first);
        assert_eq!(drawn_n(&a), Some(readings(&a, w0, w1)));
    }

    #[test]
    fn the_log_scale_of_a_chart_is_a_key_and_a_button_kept_for_the_next_run_and_refused_for_signed_readings() {
        use crate::charts::{log_on, log_scale_ok, PLOT};
        use crate::telemetry::{ch, NCH};
        let Some((mut a, dir)) = gale_app("0") else { return };
        press(&mut a, F(4));
        a.update(0.05);
        a.draw();
        // what a log scale is for: the readings of those charts are never below zero, in the two hours the game starts with
        let history = a.game().unwrap().sim.history_visible().to_vec();
        assert!(history.len() > 100);
        for s in &history {
            // (the field of view of the operator's camera is in the samples that reach Earth after the start)
            for c in (0..NCH).filter(|c| log_scale_ok(*c) && *c != ch::CAM_FOV) {
                assert!(s.v[c] >= 0.0 && s.v[c].is_finite(), "channel {} is {} at {}", c, s.v[c], s.t);
            }
        }
        assert!(history.iter().all(|s| s.v[ch::LIGHT] > 0.0), "there is always starlight: the light level never reaches zero");
        assert!((0..NCH).any(|c| !log_scale_ok(c) && history.iter().any(|s| s.v[c] < 0.0)), "and some of the charts that have no log scale are below zero");

        let toast = |a: &App| a.game().unwrap().toast_text().map(String::from).unwrap_or_default();
        let on_disk = |bit: usize| Prefs::load(dir.path()).chart_log >> bit & 1;
        let l_buttons = |a: &mut App| {
            a.draw();
            a.ui.hits.iter().filter(|h| h.act == Act::Key(Char('l'), Mods::NONE)).count()
        };
        let plot = |a: &mut App| {
            a.draw();
            let c = &a.canvas;
            (PLOT.y - 4..PLOT.bottom() + 4).flat_map(|y| (PLOT.x - 56..PLOT.right()).map(move |x| (x, y))).map(|(x, y)| c.get(x, y)).collect::<Vec<_>>()
        };
        // the note beside the name of the chart
        let note_pixels = |a: &mut App| {
            a.draw();
            (48..62).flat_map(|y| (300..600).map(move |x| (x, y))).filter(|&(x, y)| a.canvas.get(x, y) != pal::BG).count()
        };

        // a chart is linear until L; the key turns the log scale on and off, says so, and writes it to the preferences
        a.game_mut().unwrap().chart.sel = ch::LIGHT;
        let (linear, plain_note) = (plot(&mut a), note_pixels(&mut a));
        assert_eq!((a.prefs.chart_log, on_disk(ch::LIGHT)), (0, 0));
        assert_eq!(l_buttons(&mut a), 1, "the button is there");
        press(&mut a, Char('l'));
        assert!(log_on(&a.prefs, ch::LIGHT) && !log_on(&a.prefs, ch::PRESSURE), "only this chart");
        assert_eq!(toast(&a), "Light level: log scale");
        assert_eq!(on_disk(ch::LIGHT), 1, "the next run remembers it");
        let log = plot(&mut a);
        assert_ne!(linear, log, "the picture of the chart changes");
        assert!(note_pixels(&mut a) > plain_note, "and a note says LOG SCALE");
        press(&mut a, Char('l'));
        assert!(!log_on(&a.prefs, ch::LIGHT) && toast(&a) == "Light level: linear scale" && on_disk(ch::LIGHT) == 0);
        assert_eq!(plot(&mut a), linear, "linear again, as it was");

        // the mouse does the same through the button
        assert!(click_key(&mut a, Char('l')) && log_on(&a.prefs, ch::LIGHT));
        assert_eq!(plot(&mut a), log);

        // each chart has its own scale, the choice stays with the chart when another is shown and when the page is left
        press(&mut a, Down);
        assert_eq!(a.game().unwrap().chart.sel, ch::LIGHT + 1);
        assert!(!log_on(&a.prefs, a.game().unwrap().chart.sel));
        press(&mut a, F(2));
        press(&mut a, F(4));
        press(&mut a, Up);
        assert!(log_on(&a.prefs, ch::LIGHT));

        // the charts with readings below zero refuse it, with the reason; the button is there and does the same
        for c in [ch::AIR_TEMP, ch::LV, ch::ALTITUDE, ch::PITCH, ch::LON] {
            a.game_mut().unwrap().chart.sel = c;
            let before = a.prefs.chart_log;
            assert_eq!(l_buttons(&mut a), 1, "the button of channel {} is there, and says n/a", c);
            press(&mut a, Char('l'));
            assert!(toast(&a).contains("never negative"), "{}", toast(&a));
            assert!(click_key(&mut a, Char('l')));
            assert_eq!((a.prefs.chart_log, log_on(&a.prefs, c)), (before, false), "channel {}", c);
        }
        // a preference file written by hand cannot put a log scale on a chart that cannot have one
        a.prefs = Prefs::from_text(&format!("chartlog={:x}\n", 1u64 << ch::AIR_TEMP | 1 << ch::LIGHT));
        assert!(!log_on(&a.prefs, ch::AIR_TEMP) && log_on(&a.prefs, ch::LIGHT));
        a.game_mut().unwrap().chart.sel = ch::AIR_TEMP;
        a.draw();
    }

    #[test]
    fn the_random_and_radio_levels_and_the_max_slope_change_in_the_settings_only_with_allow_params_edit() {
        let Some((mut a, _dir)) = gale_app("1") else { return };
        press(&mut a, F(8));
        a.update(0.05);
        a.draw();
        let level = |a: &App| a.game().unwrap().sim.chaos.level();
        let slope = |a: &App| a.game().unwrap().sim.max_slope();
        assert_eq!((level(&a), a.prefs.radio, slope(&a)), (1.0, 1.0, 14.0));
        // without the switch all three rows are locked, for the keyboard and for the mouse, and they say why
        for row in [ROW_RANDOM, ROW_RADIO, ROW_SLOPE] {
            a.game_mut().unwrap().set_sel = row;
            a.game_mut().unwrap().say("");
            press(&mut a, Right);
            assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("--allow-params-edit")), "{:?}", a.game().unwrap().toast_text());
            press(&mut a, Enter);
            click_row(&mut a, LIST_SET, row, 1);
            click_row(&mut a, LIST_SET, row, 3);
        }
        assert_eq!((level(&a), a.prefs.radio, slope(&a)), (1.0, 1.0, 14.0), "locked");
        assert_eq!(a.game().unwrap().sim.rover.max_slope, 14.0, "the rover keeps its climb ability");
        // a row that is not a parameter works as before
        a.game_mut().unwrap().set_sel = ROW_SCANLINES;
        let lines = a.prefs.scanlines;
        press(&mut a, Enter);
        assert_ne!(a.prefs.scanlines, lines);

        a.prefs.params_edit = true;
        a.game_mut().unwrap().set_sel = ROW_RANDOM;
        press(&mut a, Right);
        assert!((level(&a) - 1.01).abs() < 1e-6, "a key is a hundredth: {}", level(&a));
        press(&mut a, Left);
        press(&mut a, Left);
        assert!((level(&a) - 0.99).abs() < 1e-6, "{}", level(&a));
        a.handle(Ev::Key(Left, Mods::SHIFT));
        assert!((level(&a) - 0.89).abs() < 1e-6, "Shift is a tenth: {}", level(&a));
        a.handle(Ev::Key(Right, Mods::CTRL));
        assert!((level(&a) - 0.891).abs() < 1e-6, "Ctrl is a thousandth: {}", level(&a));
        press(&mut a, Space);
        assert_eq!(level(&a), 1.0, "Space goes to the next of the round levels");
        click_row(&mut a, LIST_SET, ROW_RANDOM, 1);
        assert_eq!(level(&a), 1.5, "a left click too");
        click_row(&mut a, LIST_SET, ROW_RANDOM, 3);
        assert!((level(&a) - 1.49).abs() < 1e-6, "and a right click goes back by a step");
        let state = a.game().unwrap().sim.state();
        assert!((state.level - 1.49).abs() < 1e-6, "a saved game keeps the level");

        a.game_mut().unwrap().set_sel = ROW_RADIO;
        press(&mut a, Right);
        assert!((a.prefs.radio - 1.01).abs() < 1e-6);
        press(&mut a, Space);
        assert_eq!(a.prefs.radio, 1.5);
        click_row(&mut a, LIST_SET, ROW_RADIO, 3);
        assert!((a.prefs.radio - 1.49).abs() < 1e-6);
        assert!((level(&a) - 1.49).abs() < 1e-6, "the radio level is not the random level");

        a.game_mut().unwrap().set_sel = ROW_SLOPE;
        press(&mut a, Right);
        assert!((slope(&a) - 14.1).abs() < 1e-9, "a key is a tenth of a degree: {}", slope(&a));
        a.handle(Ev::Key(Right, Mods::SHIFT));
        assert!((slope(&a) - 15.1).abs() < 1e-9, "Shift is a degree: {}", slope(&a));
        a.handle(Ev::Key(Left, Mods::CTRL));
        assert!((slope(&a) - 15.09).abs() < 1e-9, "Ctrl is a hundredth: {}", slope(&a));
        press(&mut a, Space);
        assert_eq!(slope(&a), 20.0, "Space goes to the next of the usual climb abilities");
        click_row(&mut a, LIST_SET, ROW_SLOPE, 3);
        assert!((slope(&a) - 19.9).abs() < 1e-9, "a right click steps back");
        click_row(&mut a, LIST_SET, ROW_SLOPE, 1);
        assert_eq!(slope(&a), 20.0, "a left click goes to the next usual one");
        assert_eq!(a.game().unwrap().sim.rover.max_slope, 20.0, "the rover climbs by it at once");
        assert_eq!(a.game().unwrap().sim.state().max_slope, 20.0, "a saved game keeps it");
        for _ in 0..170 {
            press(&mut a, Left);
        }
        assert_eq!(slope(&a), 4.0, "Left stops at the hardest game");
        for _ in 0..60 {
            a.handle(Ev::Key(Right, Mods::SHIFT));
        }
        assert_eq!(slope(&a), 60.0, "Right stops at the most extreme climber");
        press(&mut a, Space);
        assert_eq!(slope(&a), 4.0, "Space after the last goes round to the first");
        assert!((level(&a) - 1.49).abs() < 1e-6 && (a.prefs.radio - 1.49).abs() < 1e-6, "the other two parameters are not touched");
    }

    /// Types text into the dialog that is open, as the keyboard does.
    fn type_text(a: &mut App, s: &str) {
        assert!(a.wants_text(), "a dialog that takes text is open");
        a.handle(Ev::Text(s.to_string()));
    }

    fn open_page(a: &mut App, n: u8) {
        press(a, F(n));
        a.update(0.05);
        a.draw();
    }

    #[test]
    fn e_types_a_number_on_each_page_enter_applies_it_and_escape_leaves_everything_as_it_was() {
        let Some((mut a, _dir)) = gale_app("1") else { return };
        a.update(0.2);

        // the camera: the aim and the field of view, field by field
        open_page(&mut a, 1);
        assert!(!a.wants_text());
        press(&mut a, Char('e'));
        assert_eq!(a.modal, Modal::Entry);
        type_text(&mut a, "123.5");
        press(&mut a, Tab);
        type_text(&mut a, "12");
        press(&mut a, Tab);
        type_text(&mut a, "0.01");
        press(&mut a, Enter);
        assert_eq!((a.modal, a.wants_text()), (Modal::None, false));
        let cam = &a.game().unwrap().cam;
        assert_eq!((cam.az, cam.el, cam.fov), (123.5, 12.0, 0.01));
        // a click on the line under the picture types the number clicked
        for (field, what) in [(1, "the elevation"), (2, "the field of view")] {
            assert!(click_act(&mut a, Act::Row(LIST_TYPE, field)), "{} on the line can be clicked", what);
            assert_eq!(a.entry.as_ref().map(|e| (e.target, e.focus)), Some((Target::Aim, field)), "{}", what);
            press(&mut a, Escape);
        }
        assert!(click_act(&mut a, Act::Row(LIST_TYPE, 2)));
        type_text(&mut a, "0.5");
        press(&mut a, Enter);
        assert_eq!((a.game().unwrap().cam.az, a.game().unwrap().cam.fov), (123.5, 0.5), "the field of view clicked is the one typed");
        // Escape changes nothing, and a wrong value stays in the dialog with its reason
        press(&mut a, Char('e'));
        type_text(&mut a, "300");
        press(&mut a, Escape);
        assert_eq!((a.modal, a.game().unwrap().cam.az), (Modal::None, 123.5));
        press(&mut a, Char('e'));
        type_text(&mut a, "9999");
        press(&mut a, Enter);
        assert_eq!(a.modal, Modal::Entry, "9999 degrees of azimuth is not a number to take");
        assert!(a.entry.as_ref().is_some_and(|e| e.error.is_some()));
        assert_eq!(a.game().unwrap().cam.az, 123.5);
        // the keys of the console are not for the console while a number is typed
        let volume = a.prefs.volume;
        for k in [',', '.', '/', 'p'] {
            press(&mut a, Char(k));
        }
        assert_eq!((a.prefs.volume, a.prefs.muted, a.user_pause, a.modal), (volume, false, false, Modal::Entry));
        press(&mut a, Escape);
        assert_eq!(a.modal, Modal::None);

        // the map: the scale, and a centre that was not typed is left alone
        open_page(&mut a, 3);
        press(&mut a, Char('e'));
        type_text(&mut a, "2.5");
        press(&mut a, Enter);
        let map = &a.game().unwrap().map;
        assert!((map.extent_km - 2.5).abs() < 1e-9 && map.centre.is_none(), "{:?} {:?}", map.extent_km, map.centre);
        assert!(click_key(&mut a, Char('e')), "the map has a button for it");
        assert_eq!(a.modal, Modal::Entry);
        press(&mut a, Escape);

        // the commands: E and its button the speed limit, Shift+E and the button of the mast the height of the camera mast (a
        // number typed at the mast once went to the speed limit); the charts: the length of the window
        open_page(&mut a, 5);
        press(&mut a, Char('e'));
        type_text(&mut a, "3.25");
        press(&mut a, Enter);
        assert_eq!(a.game().unwrap().speed_kmh, 3.25);
        assert!(click_act(&mut a, Act::Row(LIST_TYPE, 0)), "the speed limit has a button for it");
        assert_eq!(a.entry.as_ref().map(|e| (e.target, e.focus)), Some((Target::Speed, 0)));
        press(&mut a, Escape);
        assert!(click_act(&mut a, Act::Row(LIST_TYPE, 1)), "and so has the mast");
        assert_eq!(a.entry.as_ref().map(|e| (e.target, e.focus)), Some((Target::Speed, 1)));
        type_text(&mut a, "5.1");
        press(&mut a, Enter);
        assert_eq!((a.game().unwrap().mast_m, a.game().unwrap().speed_kmh), (5.1, 3.25), "the mast typed at the mast, the speed limit kept");
        a.handle(Ev::Key(Char('e'), Mods::SHIFT));
        assert_eq!(a.entry.as_ref().map(|e| (e.target, e.focus)), Some((Target::Speed, 1)));
        type_text(&mut a, "7");
        press(&mut a, Enter);
        assert_eq!((a.game().unwrap().mast_m, a.game().unwrap().speed_kmh), (7.0, 3.25));
        open_page(&mut a, 4);
        press(&mut a, Char('e'));
        type_text(&mut a, "37");
        press(&mut a, Enter);
        assert_eq!(a.game().unwrap().chart.window_s(0.0), 37.0 * 60.0);
        assert!(click_key(&mut a, Char('e')), "and so do the charts");
        press(&mut a, Escape);

        // the pages that have nothing to type say so
        open_page(&mut a, 6);
        press(&mut a, Char('e'));
        assert_eq!(a.modal, Modal::None);
        assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("E types a value")), "{:?}", a.game().unwrap().toast_text());
    }

    /// The texts that `a` draws now.
    fn drawn_texts(a: &mut App) -> Vec<String> {
        a.canvas.marks = Some(Vec::new());
        a.draw();
        a.canvas.marks.take().unwrap().into_iter().filter_map(|m| m.text).collect()
    }

    /// The setting that takes the air out of the views: no row and always off without `--allow-params-edit`, even when the
    /// flag was left on; with it a row after the max slope, off at first, that keys and clicks turn on and off, a mark on the
    /// pictures of every vehicle while it is on, and never written into the preferences.
    #[test]
    fn the_views_without_the_air_are_a_setting_only_with_allow_params_edit_and_never_kept() {
        let Some((mut a, _dir)) = gale_app("1") else { return };
        open_page(&mut a, 8);
        let shows_row = |a: &mut App| {
            let texts = drawn_texts(a);
            (texts.iter().any(|t| t.contains("Atmosphere in the views")), a.ui.hits.iter().any(|h| h.act == Act::Row(LIST_SET, ROW_NO_AIR)))
        };
        assert_eq!(shows_row(&mut a), (false, false), "no row without the switch");
        a.game_mut().unwrap().set_sel = ROW_SLOPE;
        press(&mut a, Down);
        assert_eq!(a.game().unwrap().set_sel, ROW_SCANLINES, "Down passes from the max slope to the scan lines");
        press(&mut a, Up);
        assert_eq!(a.game().unwrap().set_sel, ROW_SLOPE);
        // a flag left on (as by a run with the switch) does nothing without it
        a.prefs.no_atmosphere = true;
        assert!(!a.prefs.no_air());
        change_setting(&mut a.prefs, ROW_NO_AIR, 0, crate::ui::Pace::Normal);
        assert!(!a.prefs.no_air() && !a.prefs.params_edit);
        a.prefs.no_atmosphere = false;

        a.prefs.params_edit = true;
        assert_eq!(shows_row(&mut a), (true, true), "the row with the switch");
        assert!(!a.prefs.no_air(), "off at first");
        a.game_mut().unwrap().set_sel = ROW_SLOPE;
        press(&mut a, Down);
        assert_eq!(a.game().unwrap().set_sel, ROW_NO_AIR, "the row comes after the max slope");
        press(&mut a, Enter);
        assert!(a.prefs.no_air(), "Enter turns it on");
        assert!(drawn_texts(&mut a).iter().any(|t| t.contains("off  (NO ATMOSPHERE)")));
        press(&mut a, Right);
        assert!(!a.prefs.no_air(), "and a key off again");
        click_row(&mut a, LIST_SET, ROW_NO_AIR, 1);
        assert!(a.prefs.no_air(), "a click on");
        press(&mut a, Down);
        assert_eq!(a.game().unwrap().set_sel, ROW_DETAIL);
        press(&mut a, Down);
        assert_eq!(a.game().unwrap().set_sel, ROW_SCANLINES);
        let mut all = faults(&mut a, "settings with the row of the air");
        for vehicle in 0..3 {
            open_page(&mut a, 1);
            let texts = drawn_texts(&mut a);
            assert!(texts.iter().any(|t| t.starts_with("NO ATMOSPHERE")), "{:?}: the picture says it: {:?}", a.game().unwrap().vehicle, texts);
            let what = format!("{:?} F1 without the air", a.game().unwrap().vehicle);
            all.extend(faults(&mut a, &what));
            if vehicle < 2 {
                press(&mut a, Char('o'));
            }
        }
        assert!(all.is_empty(), "{} faults:\n{}", all.len(), all.join("\n"));
        // never kept: the preferences file does not have it and a run without the switch has it off
        assert!(!a.prefs.to_text().contains("atmos") && !a.prefs.to_text().contains("air"), "{}", a.prefs.to_text());
        let next_run = Prefs::from_text(&a.prefs.to_text());
        assert!(!next_run.no_atmosphere && !next_run.no_air());
        let with_switch = Prefs { params_edit: true, ..Prefs::from_text(&a.prefs.to_text()) };
        assert!(!with_switch.no_air(), "a new run with the switch starts with the air too");
        a.prefs.params_edit = false;
        open_page(&mut a, 1);
        assert!(!drawn_texts(&mut a).iter().any(|t| t.starts_with("NO ATMOSPHERE")), "no mark without the switch");
    }

    /// The faults of the layout of what `a` draws now (`gfx::layout_faults`), each with the name of the screen.
    fn faults(a: &mut App, what: &str) -> Vec<String> {
        a.canvas.marks = Some(Vec::new());
        a.draw();
        let marks = a.canvas.marks.take().unwrap();
        assert!(marks.iter().any(|m| m.text.is_some()), "{}: something is written", what);
        crate::gfx::layout_faults(&marks).into_iter().map(|f| format!("{}: {}", what, f)).collect()
    }

    /// No text of the screens outside a game is written over another or hidden under a box drawn after it: the menu, the new
    /// game form (with a long message and wrong fields), the help, and the lists of saved games.
    #[test]
    fn nothing_on_the_screens_outside_a_game_is_written_over_a_text() {
        let Some((mut a, _dir)) = app() else { return };
        let mut all = faults(&mut a, "menu");
        a.open_setup(Screen::Menu);
        all.extend(faults(&mut a, "new game"));
        a.setup.message = "x".repeat(200);
        for i in 0..setup::FIELDS {
            a.setup.field(i).set("nonsense that is not a value of any field at all");
        }
        all.extend(faults(&mut a, "new game, all wrong"));
        press(&mut a, Escape);
        press(&mut a, Char('h'));
        all.extend(faults(&mut a, "help"));
        press(&mut a, Escape);
        for mode in [SaveMode::Load, SaveMode::Save] {
            a.open_saves(mode, Screen::Menu);
            all.extend(faults(&mut a, &format!("{:?}", mode)));
            press(&mut a, Escape);
        }
        assert!(all.is_empty(), "{} faults:\n{}", all.len(), all.join("\n"));
    }

    #[test]
    fn the_menu_shows_the_end_of_a_long_folder() {
        assert_eq!(tail(Path::new("/data/mars"), 12), "/data/mars");
        assert_eq!(tail(Path::new("/a/very/long/path/to/mars/data"), 13), ".../mars/data");
        assert_eq!(tail(Path::new("/a/very/long/path/to/mars/data"), 12), "...mars/data");
    }

    /// No text of the pages of a game (F1 .. F8 of the rover and of both orbiters, with the dialog that types a number where
    /// a page has one) is written over another or hidden under a box drawn after it.
    #[test]
    fn nothing_on_the_pages_of_a_game_is_written_over_a_text() {
        let Some((mut a, _dir)) = gale_app("1") else { return };
        a.update(0.2);
        let mut all = Vec::new();
        for vehicle in 0..3 {
            for page in 1..=8 {
                open_page(&mut a, page);
                let what = format!("{:?} F{}", a.game().unwrap().vehicle, page);
                all.extend(faults(&mut a, &what));
                press(&mut a, Char('e'));
                if a.modal == Modal::Entry {
                    all.extend(faults(&mut a, &format!("{} typing", what)));
                    press(&mut a, Escape);
                }
                a.game_mut().unwrap().toast = None;
            }
            if vehicle < 2 {
                press(&mut a, Char('o'));
            }
        }
        // the camera of the rover turned all round: the labels of the machines and the places near it stay in the picture
        // when they are at its edge
        press(&mut a, Char('o'));
        open_page(&mut a, 1);
        a.game_mut().unwrap().toast = None;
        let mut labels = 0;
        for az in (0..360).step_by(2) {
            a.game_mut().unwrap().cam.az = az as f64;
            a.canvas.marks = Some(Vec::new());
            a.draw();
            labels += a.canvas.marks.take().unwrap().into_iter().filter_map(|m| m.text).filter(|t| t.ends_with(" m") && !t.starts_with("D ")).count();
            let what = format!("{:?} F1 at {} deg", a.game().unwrap().vehicle, az);
            all.extend(faults(&mut a, &what));
        }
        assert!(labels > 0, "no place or machine was labelled round the rover");
        // in the first hour of the X12 flare of 2024 (as the pictures show Mars, a light time of 16 minutes earlier) the
        // sensors say what it is and that the relays are blinded
        drop(a);
        let Some((mut a, _dir)) = gale_app_at("1", "2024-05-20 06:20:00") else { return };
        a.update(0.2);
        open_page(&mut a, 2);
        let mut texts = Vec::new();
        a.canvas.marks = Some(Vec::new());
        a.draw();
        texts.extend(a.canvas.marks.take().unwrap().into_iter().filter_map(|m| m.text));
        assert!(texts.iter().any(|t| t.contains("x12 flare")) && texts.iter().any(|t| t.contains("relays are blinded")), "{:?}", texts);
        all.extend(faults(&mut a, "X12 flare F2"));
        assert!(all.is_empty(), "{} faults:\n{}", all.len(), all.join("\n"));
    }

    /// The new game form raises the camera mast before the start (and remembers it for the next form); in the game the
    /// commands page sets the height of the next mast command (E, ; and ') and M sends it like any other command.
    #[test]
    fn the_camera_mast_starts_where_the_form_says_and_the_commands_page_sends_it_up_or_down_with_m() {
        let Some((mut a, _dir)) = app() else { return };
        let tile = crate::ctx::TileId::containing(setup::PRESETS[0].lon, setup::PRESETS[0].lat).unwrap();
        if !a.assets.geo.ctx.is_ready(tile) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return;
        }
        a.assets.geo.ctx.set_offline(true);
        a.open_setup(Screen::Menu);
        a.setup.apply_preset(0);
        a.setup.date.set("2021-03-10 20:42:00");
        a.setup.level.set("0");
        for (typed, ok) in [("150.01", false), ("-1", false), ("high", false), ("75", true)] {
            a.setup.mast.set(typed);
            assert_eq!(a.setup.valid(setup::F_MAST), ok, "{}", typed);
        }
        a.draw();
        press(&mut a, Enter);
        wait_for_game(&mut a, 240.0);
        assert_eq!(a.screen, Screen::Game, "{:?}", a.job_error);
        assert_eq!(a.prefs.mast, 75.0, "the next form starts with it");
        let g = a.game().unwrap();
        assert_eq!((g.sim.truth_mast(), g.sim.view_mast(), g.eye_m(), g.mast_m), ((75.0, 75.0), 75.0, crate::game::EYE_M + 75.0, 75.0));
        // the line under the rover's picture has the height of the point of view next to the altitude; an orbiter's has none
        open_page(&mut a, 1);
        assert!(drawn(&mut a).iter().any(|t| t.contains("  ALT ") && t.ends_with("  POV 75.00 m")), "the point of view is next to the altitude");
        press(&mut a, Char('o'));
        assert!(drawn(&mut a).iter().all(|t| !t.contains("POV ")), "an orbiter has no mast");
        press(&mut a, Char('o'));
        press(&mut a, Char('o'));
        assert_eq!(a.game().unwrap().vehicle, crate::comms::Node::Rover);
        open_page(&mut a, 5);
        press(&mut a, Char('e'));
        press(&mut a, Tab);
        type_text(&mut a, "42.5");
        press(&mut a, Enter);
        let g = a.game().unwrap();
        assert_eq!((g.mast_m, g.speed_kmh), (42.5, 12.0), "the dialog types the mast and leaves the speed limit");
        press(&mut a, Char(';'));
        a.handle(Ev::Key(Char('\''), Mods::SHIFT));
        assert_eq!(a.game().unwrap().mast_m, 51.5, "a metre down, ten up");
        let volume = a.prefs.volume;
        assert!(click_key(&mut a, Char('m')), "the page has a button for it");
        let g = a.game().unwrap();
        assert_eq!(g.sim.cmds.last().map(|c| c.kind.clone()), Some(crate::sim::CmdKind::Mast(51.5)));
        assert_eq!(a.prefs.volume, volume);
    }

    /// The texts drawn now.
    fn drawn(a: &mut App) -> Vec<String> {
        a.canvas.marks = Some(Vec::new());
        a.draw();
        a.canvas.marks.take().unwrap().into_iter().filter_map(|m| m.text).collect()
    }

    /// Runs the game until a vehicle has `more` samples more that have reached Earth than `had`, and returns how many have.
    fn run_samples(a: &mut App, node: crate::comms::Node, had: usize, more: usize) -> usize {
        for _ in 0..400 {
            let now = a.game().unwrap().sim.history_of(node).len();
            if now >= had + more {
                return now;
            }
            a.update(0.5);
        }
        panic!("no new samples of {:?} in 200 s", node);
    }

    #[test]
    fn the_sensors_and_the_charts_have_the_camera_of_each_vehicle_its_point_of_view_on_the_mast_field_of_view_heading_and_tilt() {
        use crate::comms::Node;
        use crate::telemetry::ch;
        let Some((mut a, _dir)) = gale_app("0") else { return };
        let counts = |a: &App| Node::ALL.map(|n| a.game().unwrap().sim.history_of(n).len());
        let cam = |a: &App, n: Node, from: usize| -> Vec<[f32; 4]> {
            a.game().unwrap().sim.history_of(n)[from..].iter().map(|s| [s.v[ch::CAM_MAST], s.v[ch::CAM_FOV], s.v[ch::CAM_AZ], s.v[ch::CAM_EL]]).collect()
        };
        // the samples from before the start have the rover's mast but no camera of the operator, who was not there yet
        let start = counts(&a);
        let early = cam(&a, Node::Rover, 0);
        assert!(early.len() > 100 && early[..start[0] - 5].iter().all(|v| v[0] == 0.0 && v[1].is_nan()), "{:?}", &early[..3]);
        assert!(cam(&a, Node::Lmo, 0)[..start[1] - 5].iter().all(|v| v.iter().all(|x| x.is_nan())), "an orbiter has no mast");

        // the rover's camera turns and zooms: every sample that reaches Earth from then on has it
        let g = a.game_mut().unwrap();
        (g.cam.fov, g.cam.az, g.cam.el) = (2.0, 100.25, 10.5);
        let had = run_samples(&mut a, Node::Rover, start[0], 2);
        let g = a.game_mut().unwrap();
        (g.cam.fov, g.cam.az, g.cam.el) = (0.5, 200.0, -20.0);
        let now = run_samples(&mut a, Node::Rover, had, 2);
        let rover = cam(&a, Node::Rover, start[0]);
        let (first, then) = rover.split_at(had - start[0]);
        assert!(first.iter().all(|v| v[1..] == [2.0, 100.25, 10.5]), "{:?}", first);
        assert!(then.len() >= 2 && then.iter().all(|v| v[1..] == [0.5, 200.0, -20.0] && v[0] == 0.0), "the newer have the new camera: {:?}", then);
        assert_eq!(rover.len(), now - start[0]);

        // the sensors show the camera now, in the style of the field of view of the settings, which U changes there
        open_page(&mut a, 2);
        click_row(&mut a, LIST_SENS, ch::CAM_FOV, 1);
        a.game_mut().unwrap().cam.fov = 0.25;
        let texts = drawn(&mut a);
        for want in ["Camera POV height", "Camera FOV", "Camera heading", "Camera tilt", "0\u{b0}15'00.0\"", "200.000\u{b0} SSW", "-20.000\u{b0}", "0 m"] {
            assert!(texts.iter().any(|t| t == want), "{} is not on the sensors page", want);
        }
        press(&mut a, Char('u'));
        assert!(drawn(&mut a).iter().any(|t| t == "0.25000\u{b0}"), "U writes it in decimal degrees");
        press(&mut a, Char('u'));

        // the charts draw it over time
        open_page(&mut a, 4);
        click_row(&mut a, LIST_CHART, ch::CAM_FOV, 1);
        assert!(drawn(&mut a).iter().any(|t| t == "latest 0.5000000 \u{b0}"), "{:?}", drawn(&mut a).iter().filter(|t| t.starts_with("latest")).collect::<Vec<_>>());
        let g = a.game().unwrap();
        let (t0, t1, ..) = crate::charts::visible_span(g).unwrap();
        let fovs: Vec<f64> = crate::charts::samples(g, ch::CAM_FOV, t0, t1).into_iter().map(|p| p.1).filter(|v| v.is_finite()).collect();
        assert!(fovs.contains(&2.0) && fovs.last() == Some(&0.5), "{:?}", fovs);

        // an orbiter has a camera of its own (MPO: LMO has no way to Earth now and keeps its samples on board), and the
        // rover's stays as it was left while the operator is away
        press(&mut a, Char('o'));
        press(&mut a, Char('o'));
        assert_eq!(a.game().unwrap().vehicle, Node::Mpo);
        let g = a.game_mut().unwrap();
        (g.cam.fov, g.cam.az, g.cam.el) = (0.01, 33.0, -60.0);
        let before = counts(&a);
        run_samples(&mut a, Node::Mpo, before[2], 2);
        let mpo = cam(&a, Node::Mpo, before[2]);
        assert!(mpo.len() >= 2 && mpo.iter().all(|v| v[0].is_nan() && v[1..] == [0.01, 33.0, -60.0]), "{:?}", mpo);
        let rover = cam(&a, Node::Rover, before[0]);
        assert!(rover.len() >= 2 && rover.iter().all(|v| v[1..] == [0.25, 200.0, -20.0]), "zoomed in on the sensors page: {:?}", rover);
        open_page(&mut a, 2);
        let texts = drawn(&mut a);
        assert!(texts.iter().any(|t| t == "-") && texts.iter().any(|t| t == "0\u{b0}00'36.0\""), "an orbiter has no mast");
    }

    #[test]
    fn the_settings_type_their_numbers_with_e_enter_and_a_button_and_the_locked_ones_say_why_not() {
        let Some((mut a, _dir)) = gale_app("1") else { return };
        a.update(0.2);
        open_page(&mut a, 8);
        let buttons = |a: &mut App, row: usize| -> usize {
            a.draw();
            a.ui.hits.iter().filter(|h| matches!(h.act, Act::Row(LIST_SET_BTN, i) if i / 3 == row)).count()
        };
        // a row that is not a number has no buttons for one, a locked parameter has none either
        for row in [ROW_SCANLINES, ROW_RANDOM, ROW_RADIO, ROW_SLOPE, ROW_DETAIL, ROW_SAVE] {
            assert_eq!(buttons(&mut a, row), 0, "row {}", row);
        }
        assert_eq!(buttons(&mut a, ROW_VOLUME), 3, "[-] [+] [TYPE]");
        a.game_mut().unwrap().set_sel = ROW_SCANLINES;
        press(&mut a, Char('e'));
        assert_eq!(a.modal, Modal::None);
        assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("E types a value")));
        for row in [ROW_RANDOM, ROW_RADIO, ROW_SLOPE, ROW_DETAIL] {
            a.game_mut().unwrap().set_sel = row;
            a.game_mut().unwrap().say("");
            for k in [Char('e'), Enter] {
                press(&mut a, k);
                assert_eq!(a.modal, Modal::None, "row {} is locked", row);
                assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("--allow-params-edit")), "{:?}", a.game().unwrap().toast_text());
            }
        }

        // the volume: E, Enter and the buttons
        a.game_mut().unwrap().set_sel = ROW_VOLUME;
        a.prefs.volume = 0.7;
        press(&mut a, Char('e'));
        type_text(&mut a, "35.5");
        press(&mut a, Enter);
        assert_eq!(a.prefs.volume, 0.355);
        press(&mut a, Enter);
        assert_eq!(a.modal, Modal::Entry, "Enter on a number types it");
        type_text(&mut a, "0");
        press(&mut a, Enter);
        assert_eq!((a.prefs.volume, a.modal), (0.0, Modal::None), "0 is a volume");
        let button = |a: &mut App, row: usize, kind: usize, mods: Mods| {
            a.draw();
            let h = a.ui.hits.iter().find(|h| h.act == Act::Row(LIST_SET_BTN, row * 3 + kind)).copied().expect("the button is there");
            a.handle(Ev::Mods(mods));
            a.handle(Ev::Click { x: h.rect.x + h.rect.w / 2, y: h.rect.y + h.rect.h / 2, button: 1 });
            a.handle(Ev::Mods(Mods::NONE));
        };
        button(&mut a, ROW_VOLUME, 1, Mods::NONE);
        assert_eq!(a.prefs.volume, 0.01, "[+] is a percent");
        button(&mut a, ROW_VOLUME, 1, Mods::SHIFT);
        assert!((a.prefs.volume - 0.06).abs() < 1e-6, "Shift is five percent: {}", a.prefs.volume);
        button(&mut a, ROW_VOLUME, 0, Mods::CTRL);
        assert!((a.prefs.volume - 0.059).abs() < 1e-6, "Ctrl is a tenth of a percent: {}", a.prefs.volume);
        button(&mut a, ROW_VOLUME, 2, Mods::NONE);
        assert_eq!(a.modal, Modal::Entry, "[TYPE]");
        press(&mut a, Escape);
        assert!((a.prefs.volume - 0.059).abs() < 1e-6, "Escape leaves it");

        // with --allow-params-edit the parameters of the world have the buttons and the dialog too
        a.prefs.params_edit = true;
        for row in [ROW_RANDOM, ROW_RADIO, ROW_SLOPE, ROW_DETAIL] {
            assert_eq!(buttons(&mut a, row), 3, "row {}", row);
        }
        assert_eq!(a.prefs.detail_use_time_s, 2.0);
        a.game_mut().unwrap().set_sel = ROW_DETAIL;
        press(&mut a, Char('e'));
        type_text(&mut a, "4.25");
        press(&mut a, Enter);
        assert_eq!(a.prefs.detail_use_time_s, 4.25);
        button(&mut a, ROW_DETAIL, 1, Mods::SHIFT);
        assert_eq!(a.prefs.detail_use_time_s, 5.25);
        button(&mut a, ROW_DETAIL, 0, Mods::NONE);
        assert_eq!(a.prefs.detail_use_time_s, 5.20);
        press(&mut a, Char('e'));
        type_text(&mut a, "0");
        press(&mut a, Enter);
        assert_eq!(a.prefs.detail_use_time_s, 0.0);
        button(&mut a, ROW_DETAIL, 1, Mods::NONE);
        assert_eq!(a.prefs.detail_use_time_s, 0.05);
        button(&mut a, ROW_DETAIL, 0, Mods::NONE);
        button(&mut a, ROW_DETAIL, 0, Mods::NONE);
        assert_eq!(a.prefs.detail_use_time_s, 0.0);
        a.game_mut().unwrap().set_sel = ROW_RADIO;
        press(&mut a, Char('e'));
        type_text(&mut a, "0,002");
        press(&mut a, Enter);
        assert_eq!(a.prefs.radio, 0.002, "a comma is a decimal point");
        button(&mut a, ROW_RADIO, 1, Mods::SHIFT);
        assert!((a.prefs.radio - 0.102).abs() < 1e-6, "{}", a.prefs.radio);
        a.game_mut().unwrap().set_sel = ROW_RANDOM;
        press(&mut a, Enter);
        type_text(&mut a, "1.25");
        press(&mut a, Enter);
        assert_eq!(a.game().unwrap().sim.chaos.level(), 1.25);
        a.game_mut().unwrap().set_sel = ROW_SLOPE;
        press(&mut a, Char('e'));
        type_text(&mut a, "37.25");
        press(&mut a, Enter);
        assert_eq!(a.game().unwrap().sim.max_slope(), 37.25);
        button(&mut a, ROW_SLOPE, 0, Mods::NONE);
        assert!((a.game().unwrap().sim.max_slope() - 37.15).abs() < 1e-9);
        press(&mut a, Char('e'));
        type_text(&mut a, "61");
        press(&mut a, Enter);
        assert_eq!(a.modal, Modal::Entry, "61 degrees is too much of a climb");
        press(&mut a, Escape);
        assert!((a.game().unwrap().sim.max_slope() - 37.15).abs() < 1e-9);

        // without sound there is no volume to type
        a.prefs.no_sound = true;
        assert_eq!(buttons(&mut a, ROW_VOLUME), 0);
        a.game_mut().unwrap().set_sel = ROW_VOLUME;
        press(&mut a, Char('e'));
        assert_eq!(a.modal, Modal::None);
        assert!(a.game().unwrap().toast_text().is_some_and(|t| t.contains("--no-sound")), "{:?}", a.game().unwrap().toast_text());
    }

    #[test]
    fn the_a_key_and_its_button_switch_the_auto_camera_on_the_camera_page_and_it_keeps_the_game_as_it_was() {
        let Some((mut a, _dir)) = gale_app("0") else { return };
        a.update(0.2);
        assert!(!a.game().unwrap().auto.on, "a game starts with the camera in the hands of the operator");
        assert!(click_key(&mut a, Char('a')), "the camera page has the button");
        assert!(a.game().unwrap().auto.on && a.game().unwrap().toast_text().is_some_and(|t| t.contains("auto camera on")), "{:?}", a.game().unwrap().toast_text());
        // the picture is drawn with it and says what it does; the game goes on, one second per second
        let (t, cam) = (a.game().unwrap().sim.earth_time(), a.game().unwrap().cam);
        for n in 0..20 {
            a.update(1.0);
            if n % 5 == 4 {
                a.draw();
            }
        }
        let g = a.game().unwrap();
        assert!((g.sim.earth_time() - t - 20.0).abs() < 1e-3, "{}", g.sim.earth_time() - t);
        assert!((g.cam.az, g.cam.el, g.cam.fov) != (cam.az, cam.el, cam.fov), "it moved the camera: {:?} -> {:?} ({})", cam, g.cam, g.auto.status());
        press(&mut a, Char('a'));
        assert!(!a.game().unwrap().auto.on && a.game().unwrap().toast_text().is_some_and(|t| t.contains("auto camera off")));
        // the other pages have no use for the key
        press(&mut a, F(3));
        press(&mut a, Char('a'));
        assert!(!a.game().unwrap().auto.on);
    }
}

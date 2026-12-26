//! The app as a state machine: touches, keys and picker results in; a
//! picture, sound and requests to the platform out. Nothing here touches
//! Android, so it runs (and is tested) anywhere.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ezgb::cheat::{Cheats, Choice};
use ezgb::console::{Console, Pad, unix_time};
use ezgb::fb::Framebuffer;
use ezgb::gba::{SCREEN_H, SCREEN_W, key};
use ezgb::pace::{GB_FPS, Pacer, Refresh, next_speed, speed_label};
use ezgb::ui::config::write_file;
use ezgb::ui::draw::{self, color};
use ezgb::ui::widgets::{Event, Menu, UiKey};
use ezgb::video::{Filter, Scaler};

use crate::layout::{Layout, canvas_size};
use crate::overlay;
use crate::store::{Settings, Store};

/// A finger on the screen, in canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Touch {
    Down { id: i32, x: f32, y: f32 },
    Move { id: i32, x: f32, y: f32 },
    Up { id: i32, x: f32, y: f32 },
    Cancel,
}

/// A gamepad or keyboard button, by position (Android's own names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    /// The bottom face button (Android's BUTTON_A, Xbox A).
    South,
    East,
    West,
    North,
    Start,
    Select,
    /// The shoulder buttons.
    L,
    R,
    /// A trigger: steps the speed (normal, x2, x4, x8).
    Speed,
    /// The system back button, Escape, or a pad's Back/Mode button.
    Back,
}

/// What the file picker came back with.
#[derive(Clone, Debug, PartialEq)]
pub enum Picked {
    File(PathBuf),
    Cancelled,
    Failed(String),
}

/// Something only the platform can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    OpenPicker,
    /// Ask for a cheat code and its name, starting from these.
    AskCheat { code: String, name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Library,
    Playing,
    Menu,
    /// The system file picker is open.
    Picking,
    Cheats,
    /// The dialog that asks for a cheat is open.
    Typing,
}

/// Pause-menu items, in order.
const MENU: [&str; 10] = [
    "Resume",
    "Save state",
    "Load state",
    "Speed",
    "Cheats",
    "Change game",
    "Reset game",
    "Filter",
    "Sound",
    "How to play",
];

/// The first-play card, also under "How to play" in the menu.
const TIPS: [&str; 7] = [
    "D-pad, A, B (L, R): play",
    "START: start or pause it",
    ">>: speed up (x2, x4, x8)",
    "MENU: save, load, change game",
    "A gamepad works too.",
    "Your place is kept when you leave.",
    "",
];

pub struct App {
    store: Store,
    settings: Settings,
    machine: Option<Console>,
    /// The game's battery file and the RAM last written to it.
    battery: Option<(PathBuf, Vec<u8>)>,
    battery_checked: Instant,
    screen: Screen,
    /// Where Back from the library or the picker goes.
    came_from: Screen,
    menu: Menu,
    cheats: Cheats,
    cheat_menu: Menu,
    library: Menu,
    library_roms: Vec<PathBuf>,
    /// Canvas rows under the status bar or the camera.
    top: usize,
    layout: Layout,
    fb: Framebuffer,
    scaler: Scaler,
    /// The game picture at the layout's scale, redone when frames run.
    picture: Option<Vec<u32>>,
    /// The touch controls drawn on black, for the buttons held (None when
    /// hidden) and the speed; redrawn only when those change.
    backdrop: Option<((Option<Pad>, u32), Framebuffer)>,
    /// Fast-forward: 1 (normal), 2, 4 or 8.
    speed: u32,
    /// The "How to play" card is up; the game waits under it.
    tips: bool,
    pacer: Pacer,
    /// The screen's refreshes, and the frames they ask for while the game
    /// goes by them and not by `pacer`.
    refresh: Refresh,
    refreshed_at: Instant,
    owed: Option<u64>,
    touches: Vec<(i32, f32, f32)>,
    /// Where a touch on a menu started, for dragging through long lists.
    drag: Option<(i32, f32, f32)>,
    keys: Pad,
    stick: Pad,
    /// When the app last went to the background.
    away: Option<Instant>,
    /// Hidden while a gamepad is in use; a touch brings them back.
    show_touch: bool,
    toast: Option<(String, Instant)>,
    requests: Vec<Request>,
    samples: Vec<i16>,
}

/// Load a state file. A damaged one leaves the game as it was.
fn load_state(m: &mut Console, path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|_| "No saved state for this game yet")?;
    m.load(&bytes).map_err(|e| format!("State not loaded: {e}"))
}

/// Rename a save file that cannot be used to the first free `.sav.old1`, 2...
fn set_aside(file: &Path) -> std::io::Result<()> {
    let free = (1u32..).map(|n| file.with_extension(format!("sav.old{n}"))).find(|p| !p.exists());
    std::fs::rename(file, free.expect("a free name"))
}

/// When a file was last written, if it is there.
fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn sound_label(on: bool) -> String {
    format!("Sound: {}", if on { "on" } else { "off" })
}

impl App {
    /// Start up: the last game is booted and resumed where it was left.
    pub fn new(root: PathBuf, canvas: (usize, usize)) -> Self {
        let store = Store::new(root);
        let settings = store.load_settings();
        let (cw, ch) = canvas;
        let mut app = App {
            scaler: Scaler::new(settings.filter),
            store,
            settings,
            machine: None,
            battery: None,
            battery_checked: Instant::now(),
            screen: Screen::Library,
            came_from: Screen::Library,
            menu: Menu::new("Paused", Vec::new()),
            cheats: Cheats::default(),
            cheat_menu: Menu::new("Cheats", Vec::new()),
            library: Menu::new("Games", Vec::new()),
            library_roms: Vec::new(),
            top: 0,
            layout: Layout::new(canvas, (SCREEN_W, SCREEN_H), 0),
            fb: Framebuffer::new(cw, ch),
            picture: None,
            backdrop: None,
            speed: 1,
            tips: false,
            pacer: Pacer::new(GB_FPS),
            refresh: Refresh::default(),
            refreshed_at: Instant::now(),
            owed: None,
            touches: Vec::new(),
            drag: None,
            keys: 0,
            stick: 0,
            away: None,
            show_touch: true,
            toast: None,
            requests: Vec::new(),
            samples: Vec::new(),
        };
        app.refresh_menu();
        app.refresh_library();
        if let Some(rom) = app.settings.rom.clone().filter(|r| r.exists()) {
            app.boot(&rom, true);
        }
        app
    }

    /// The window's size in canvas pixels changed (rotation, split screen).
    pub fn resize(&mut self, canvas: (usize, usize)) {
        let size = self.machine.as_ref().map_or((SCREEN_W, SCREEN_H), Console::size);
        let layout = Layout::new(canvas, size, self.top);
        if layout != self.layout {
            let (cw, ch) = canvas;
            self.layout = layout;
            self.fb = Framebuffer::new(cw, ch);
            self.picture = None;
            self.backdrop = None;
        }
    }

    /// The status bar or the camera covers this many canvas rows at the top.
    pub fn set_top(&mut self, top: usize) {
        if top != self.top {
            self.top = top;
            self.resize(self.layout.canvas);
        }
    }

    /// The canvas for a screen of `w` x `h` pixels.
    pub fn canvas_for(w: usize, h: usize) -> (usize, usize) {
        canvas_size(w, h)
    }

    pub fn canvas(&self) -> (usize, usize) {
        self.layout.canvas
    }

    pub fn sound_on(&self) -> bool {
        self.settings.sound
    }

    pub fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.requests)
    }

    /// Sound produced since the last call.
    pub fn take_samples(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.samples)
    }

    pub fn waiting_for_cheat(&self) -> bool {
        self.screen == Screen::Typing
    }

    pub fn waiting_for_picker(&self) -> bool {
        self.screen == Screen::Picking
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn refresh_menu(&mut self) {
        let items = MENU
            .iter()
            .map(|&item| match item {
                "Filter" => format!("Filter: {}", self.settings.filter.label()),
                "Sound" => sound_label(self.settings.sound),
                "Speed" => format!("Speed: {}", speed_label(self.speed)),
                other => other.to_string(),
            })
            .collect();
        self.menu.set_items(items);
        self.menu.min_width = draw::text_width("Filter: NTSC composite", 2);
    }

    fn refresh_library(&mut self) {
        self.library_roms = self.store.library();
        let mut items = vec!["+ Add a game...".to_string()];
        items.extend(self.library_roms.iter().map(|p| {
            p.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        }));
        self.library.set_items(items);
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.store.save_settings(&self.settings) {
            self.toast(format!("Settings not saved: {e}"));
        }
    }

    /// Load `rom` and play it, from where it was left when `resume`.
    fn boot(&mut self, rom: &Path, resume: bool) -> bool {
        let made = ezgb::romzip::read(rom).and_then(|bytes| Console::from_image(rom, &bytes));
        let mut m = match made {
            Ok(m) => m,
            Err(e) => {
                self.toast(format!("Not a ROM this can run: {e}"));
                return false;
            }
        };
        // First, as it may be this very game that is running.
        self.keep_place();
        let battery = self.store.battery(rom);
        m.set_clock(unix_time());
        let mut keep = true;
        let loaded = match std::fs::read(&battery) {
            Ok(data) => m.load_battery(&data, unix_time()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = loaded {
            // The game will write its own: never over this one.
            keep = set_aside(&battery).is_ok();
            self.toast(format!("Save RAM not loaded: {e}"));
        }
        self.cheats = std::fs::read(self.store.cheats(rom))
            .map(|text| Cheats::from_text(&String::from_utf8_lossy(&text), m.is_gba()))
            .unwrap_or_else(|_| Cheats::new(m.is_gba()));
        m.set_cheats(&self.cheats.codes());
        let place = self.store.resume(rom);
        // Save RAM newer than the place kept: the app was killed since. Going
        // back there would undo what was saved in the game.
        let stale = modified(&battery) > modified(&place);
        if resume && !stale && load_state(&mut m, &place).is_ok() {
            // The place has the clock as it was then.
            m.pass_time(modified(&place).and_then(|t| t.elapsed().ok()).map_or(0, |d| d.as_secs()));
            self.toast("Resumed where you left off");
        }
        self.battery = keep.then(|| (battery, m.save_ram().to_vec()));
        self.machine = Some(m);
        self.resize(self.layout.canvas);
        self.settings.rom = Some(rom.to_path_buf());
        self.save_settings();
        self.store.touch(rom);
        self.screen = Screen::Playing;
        self.picture = None;
        self.set_speed(1);
        if !self.settings.tips_seen {
            self.tips = true;
        }
        true
    }

    /// Run at `speed` times the console's own rate.
    fn set_speed(&mut self, speed: u32) {
        self.speed = speed;
        self.pacer = Pacer::new(GB_FPS * speed as f64);
        self.owed = None;
    }

    fn step_speed(&mut self) {
        self.set_speed(next_speed(self.speed));
        let sound = if self.speed > 1 && self.settings.sound { " (sound off)" } else { "" };
        self.toast(format!("Speed: {}{sound}", speed_label(self.speed)));
    }

    fn close_tips(&mut self) {
        if self.tips {
            self.tips = false;
            self.settings.tips_seen = true;
            self.save_settings();
            self.pacer.reset();
        }
    }

    /// Write the game's battery RAM if it changed, or `clock` and all.
    fn flush_battery(&mut self, clock: bool) {
        self.battery_checked = Instant::now();
        let (Some(m), Some((path, saved))) = (&self.machine, &mut self.battery) else { return };
        if (m.save_ram() != saved.as_slice() || clock && m.has_clock())
            && let Some(data) = m.battery(unix_time())
        {
            match write_file(path, &data) {
                Ok(()) => *saved = m.save_ram().to_vec(),
                Err(e) => self.toast(format!("Save RAM not written: {e}")),
            }
        }
    }

    /// Write the battery RAM, then where the game is: it must be the newer.
    fn keep_place(&mut self) {
        self.flush_battery(true);
        if let (Some(m), Some(rom)) = (&self.machine, &self.settings.rom) {
            let path = self.store.resume(rom);
            if let Err(e) = write_file(&path, &m.save()) {
                self.toast(format!("Could not keep your place: {e}"));
            }
        }
    }

    /// The app is going to the background (or away): keep everything.
    pub fn suspend(&mut self) {
        self.keep_place();
        if self.screen == Screen::Playing {
            self.screen = Screen::Menu;
        }
        self.touches.clear();
        self.keys = 0;
        self.stick = 0;
        self.away.get_or_insert_with(Instant::now);
    }

    /// Back from the background.
    pub fn resume(&mut self) {
        if let (Some(m), Some(since)) = (&mut self.machine, self.away.take()) {
            m.pass_time(since.elapsed().as_secs());
        }
        self.pacer.reset();
    }

    /// The screen refreshed, at `at` nanoseconds on its clock.
    pub fn refreshed(&mut self, at: i64) {
        self.refreshed_at = Instant::now();
        let due = self.refresh.at(at).filter(|_| self.speed == 1);
        if due.is_none() && self.owed.is_some() {
            self.pacer.reset();
        }
        self.owed = due.map(|n| n + self.owed.unwrap_or(0));
    }

    /// The game goes by the screen: there is nothing to do before the next
    /// [`App::refreshed`].
    pub fn follows_screen(&self) -> bool {
        self.owed.is_some()
    }

    /// Run the frames that are due, if a game is playing. Returns whether
    /// there is a new picture.
    pub fn tick(&mut self) -> bool {
        if self.screen != Screen::Playing || self.tips {
            return false;
        }
        if self.owed.is_some() && self.refreshed_at.elapsed() > Duration::from_millis(250) {
            // The refreshes stopped coming.
            self.owed = None;
            self.pacer.reset();
        }
        let pad = self.pad();
        let Some(m) = self.machine.as_mut() else { return false };
        m.set_pad(pad);
        // Sped-up sound would only pile up behind the picture: make none.
        let audible = self.speed == 1 && self.settings.sound;
        m.set_capture(audible);
        // A few frames at most per pass, so input stays fresh at any speed.
        let due = match &mut self.owed {
            Some(owed) => std::mem::take(owed),
            None => self.pacer.due(),
        };
        let due = due.min(2 + 2 * u64::from(self.speed));
        for _ in 0..due {
            m.run_frame();
        }
        self.pacer.ran(due);
        if due > 0 {
            self.picture = None;
            if audible {
                m.drain_into(&mut self.samples);
            }
        }
        if self.battery_checked.elapsed() >= Duration::from_secs(2) {
            self.flush_battery(false);
        }
        due > 0
    }

    /// Sleep until the next frame is due (only while playing).
    pub fn wait(&mut self) {
        if self.playing() && !self.follows_screen() {
            self.pacer.wait();
        }
    }

    /// A game is running (not paused, not under the "How to play" card).
    pub fn playing(&self) -> bool {
        self.screen == Screen::Playing && !self.tips
    }

    /// What the touch controls and gamepad hold.
    fn pad(&self) -> Pad {
        let touch = self.touches.iter().fold(0, |b, &(_, x, y)| b | self.layout.buttons_at(x, y));
        touch | self.keys | self.stick
    }

    // Input.

    pub fn touch(&mut self, t: Touch) {
        if !matches!(t, Touch::Cancel) {
            self.show_touch = true;
        }
        match self.screen {
            Screen::Playing => self.touch_game(t),
            Screen::Menu | Screen::Library | Screen::Cheats => self.touch_menu(t),
            Screen::Picking | Screen::Typing => {}
        }
    }

    fn touch_game(&mut self, t: Touch) {
        if self.tips {
            // Any tap puts the card away.
            if let Touch::Up { .. } = t {
                self.close_tips();
            }
            return;
        }
        match t {
            Touch::Down { id, x, y } => {
                if self.layout.on_menu(x, y) {
                    self.open_menu();
                    return;
                }
                if self.layout.on_fast(x, y) {
                    self.step_speed();
                    return;
                }
                self.touches.retain(|&(i, ..)| i != id);
                self.touches.push((id, x, y));
            }
            Touch::Move { id, x, y } => {
                if let Some(p) = self.touches.iter_mut().find(|(i, ..)| *i == id) {
                    *p = (id, x, y);
                }
            }
            Touch::Up { id, .. } => self.touches.retain(|&(i, ..)| i != id),
            Touch::Cancel => self.touches.clear(),
        }
    }

    fn touch_menu(&mut self, t: Touch) {
        let menu = match self.screen {
            Screen::Menu => &mut self.menu,
            Screen::Cheats => &mut self.cheat_menu,
            _ => &mut self.library,
        };
        let row = draw::line_height(2) as f32;
        let event = match t {
            Touch::Down { id, x, y } => {
                self.drag = Some((id, y, y));
                menu.mouse(x as i32, y as i32, false)
            }
            Touch::Move { id, y, .. } => {
                // Dragging moves through the list a row at a time.
                if let Some((d, _, last)) = &mut self.drag
                    && *d == id
                {
                    while y - *last >= row {
                        menu.key(UiKey::Up);
                        *last += row;
                    }
                    while *last - y >= row {
                        menu.key(UiKey::Down);
                        *last -= row;
                    }
                }
                Event::None
            }
            Touch::Up { id, x, y } => {
                // A tap (not a drag) on an item chooses it.
                let tap = matches!(self.drag, Some((d, start, _)) if d == id && (y - start).abs() < row);
                self.drag = None;
                if tap { menu.mouse(x as i32, y as i32, true) } else { Event::None }
            }
            Touch::Cancel => {
                self.drag = None;
                Event::None
            }
        };
        self.menu_event(event);
    }

    /// A gamepad or keyboard button went down or up. Returns whether it
    /// was used (an unused Back lets the system close the app).
    pub fn key(&mut self, k: Key, down: bool) -> bool {
        // The phone's own Back button is not a sign of a gamepad.
        if k != Key::Back {
            self.show_touch = false;
        }
        if self.screen == Screen::Playing && self.tips {
            if down {
                self.close_tips();
            }
            return true;
        }
        if self.screen == Screen::Playing {
            let bit = match k {
                Key::Up => key::UP,
                Key::Down => key::DOWN,
                Key::Left => key::LEFT,
                Key::Right => key::RIGHT,
                Key::South | Key::West => key::B,
                Key::East | Key::North => key::A,
                Key::L => key::L,
                Key::R => key::R,
                Key::Start => key::START,
                Key::Select => key::SELECT,
                Key::Back => {
                    if down {
                        self.open_menu();
                    }
                    return true;
                }
                Key::Speed => {
                    if down {
                        self.step_speed();
                    }
                    return true;
                }
            };
            if down {
                self.keys |= bit;
            } else {
                self.keys &= !bit;
            }
            return true;
        }
        if !down {
            return true;
        }
        let ui = match k {
            Key::Up => UiKey::Up,
            Key::Down => UiKey::Down,
            Key::South | Key::Start => UiKey::Enter,
            Key::East | Key::Back => UiKey::Escape,
            _ => return true,
        };
        match self.screen {
            Screen::Menu => {
                let e = self.menu.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Library => {
                if ui == UiKey::Escape && self.machine.is_none() {
                    // Nothing to go back to: let the system close the app.
                    return false;
                }
                let e = self.library.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Cheats => {
                let e = self.cheat_menu.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Playing | Screen::Picking | Screen::Typing => true,
        }
    }

    /// A stick or hat, -1 to 1 on each axis.
    pub fn stick(&mut self, x: f32, y: f32) {
        self.show_touch = false;
        let mut dirs = 0;
        if x < -0.5 {
            dirs |= key::LEFT;
        } else if x > 0.5 {
            dirs |= key::RIGHT;
        }
        if y < -0.5 {
            dirs |= key::UP;
        } else if y > 0.5 {
            dirs |= key::DOWN;
        }
        let pressed = dirs & !self.stick;
        self.stick = dirs;
        // In the menus a push moves the selection once.
        if self.screen != Screen::Playing {
            if pressed & key::UP != 0 {
                self.key(Key::Up, true);
            }
            if pressed & key::DOWN != 0 {
                self.key(Key::Down, true);
            }
        }
    }

    /// The file picker closed.
    pub fn picked(&mut self, p: Picked) {
        self.screen = self.came_from;
        match p {
            Picked::File(path) => {
                if !self.boot(&path, false) {
                    // Not something this can run: do not keep the copy.
                    let _ = std::fs::remove_file(&path);
                }
                self.refresh_library();
            }
            Picked::Cancelled => {}
            Picked::Failed(e) => self.toast(format!("Could not open that file: {e}")),
        }
    }

    /// The dialog for a cheat closed: the code and the name, or nothing.
    pub fn typed_cheat(&mut self, typed: Option<(String, String)>) {
        self.show_cheats();
        let Some((code, name)) = typed else { return };
        match self.cheats.add(&code, &name) {
            Ok(()) => self.cheats_changed(),
            Err(e) => {
                // Ask again, with what was typed.
                self.toast(e);
                self.screen = Screen::Typing;
                self.requests.push(Request::AskCheat { code, name });
            }
        }
    }

    fn show_cheats(&mut self) {
        self.cheat_menu.title = self.cheats.title().into();
        self.cheat_menu.set_items(self.cheats.items());
        self.screen = Screen::Cheats;
    }

    /// The list changed: use it, keep it and show it.
    fn cheats_changed(&mut self) {
        self.toast = None; // "Not a code" has been put right.
        if let (Some(m), Some(rom)) = (&mut self.machine, &self.settings.rom) {
            m.set_cheats(&self.cheats.codes());
            if let Err(e) = write_file(&self.store.cheats(rom), self.cheats.to_text().as_bytes()) {
                self.toast(format!("Cheats not saved: {e}"));
            }
        }
        self.show_cheats();
    }

    fn open_menu(&mut self) {
        self.touches.clear();
        self.keys = 0;
        self.menu.selected = 0;
        self.refresh_menu();
        self.screen = Screen::Menu;
    }

    fn menu_event(&mut self, e: Event) {
        match (self.screen, e) {
            (Screen::Menu, Event::Cancel) => self.play(),
            (Screen::Menu, Event::Activate(i)) => self.menu_item(i),
            (Screen::Cheats, Event::Cancel) => {
                if self.cheats.back() {
                    self.show_cheats();
                } else {
                    self.screen = Screen::Menu;
                }
            }
            (Screen::Cheats, Event::Activate(i)) => match self.cheats.choose(i) {
                Choice::Changed => self.cheats_changed(),
                Choice::Add => {
                    self.screen = Screen::Typing;
                    self.requests.push(Request::AskCheat { code: String::new(), name: String::new() });
                }
                Choice::Nothing => self.show_cheats(),
            },
            (Screen::Library, Event::Cancel) => {
                if self.machine.is_some() {
                    self.screen = Screen::Menu;
                }
            }
            (Screen::Library, Event::Activate(0)) => {
                self.came_from = Screen::Library;
                self.screen = Screen::Picking;
                self.requests.push(Request::OpenPicker);
            }
            (Screen::Library, Event::Activate(i)) => {
                if let Some(rom) = self.library_roms.get(i - 1).cloned() {
                    self.boot(&rom, true);
                    self.refresh_library();
                }
            }
            _ => {}
        }
    }

    fn play(&mut self) {
        if self.machine.is_some() {
            self.screen = Screen::Playing;
            self.pacer.reset();
        }
    }

    /// Menu items by name, so their order can change freely.
    fn item(i: usize) -> Option<&'static str> {
        MENU.get(i).copied()
    }

    fn menu_item(&mut self, i: usize) {
        let rom = self.settings.rom.clone();
        match Self::item(i) {
            Some("Resume") => self.play(),
            Some("Save state") => {
                if let (Some(m), Some(rom)) = (&self.machine, &rom) {
                    match write_file(&self.store.state(rom), &m.save()) {
                        Ok(()) => self.toast("State saved"),
                        Err(e) => self.toast(format!("State not saved: {e}")),
                    }
                }
                self.play();
            }
            Some("Load state") => {
                if let (Some(m), Some(rom)) = (&mut self.machine, &rom) {
                    let loaded = load_state(m, &self.store.state(rom));
                    match loaded {
                        Ok(()) => {
                            self.picture = None;
                            self.toast("State loaded");
                        }
                        Err(e) => self.toast(e),
                    }
                }
                self.play();
            }
            Some("Speed") => {
                self.set_speed(next_speed(self.speed));
                self.refresh_menu();
            }
            Some("Cheats") => {
                self.cheats.open();
                self.cheat_menu.selected = 0;
                self.show_cheats();
            }
            Some("How to play") => {
                self.tips = true;
                self.screen = Screen::Playing;
            }
            Some("Reset game") => {
                if let Some(rom) = rom {
                    self.boot(&rom, false);
                    self.toast("Game reset");
                }
            }
            Some("Change game") => {
                self.refresh_library();
                self.library.selected = 0;
                self.screen = Screen::Library;
            }
            Some("Filter") => {
                let i = Filter::ALL.iter().position(|&f| f == self.settings.filter).unwrap_or(0);
                self.settings.filter = Filter::ALL[(i + 1) % Filter::ALL.len()];
                self.scaler = Scaler::new(self.settings.filter);
                self.picture = None;
                self.save_settings();
                self.refresh_menu();
            }
            Some("Sound") => {
                self.settings.sound = !self.settings.sound;
                self.save_settings();
                self.refresh_menu();
            }
            _ => {}
        }
    }

    // Drawing.

    /// The screen as it stands, `canvas()` pixels.
    pub fn draw(&mut self) -> &Framebuffer {
        let l = self.layout;
        if self.screen == Screen::Playing {
            // The controls never overlap the picture: copy them in whole.
            let key = (self.show_touch.then(|| self.pad()), self.speed);
            if self.backdrop.as_ref().is_none_or(|(k, _)| *k != key) {
                let (cw, ch) = l.canvas;
                let mut layer = Framebuffer::new(cw, ch);
                if let (Some(pressed), speed) = key {
                    overlay::controls(&mut layer, &l, pressed, speed);
                }
                self.backdrop = Some((key, layer));
            }
            if let Some((_, layer)) = &self.backdrop {
                self.fb.pixels_mut().copy_from_slice(layer.as_u32_slice());
            }
        } else {
            self.fb.clear(0x00_00_00);
        }
        if self.machine.is_some() && self.screen != Screen::Library {
            self.draw_picture();
        }
        match self.screen {
            Screen::Playing => {
                if self.tips {
                    self.draw_tips();
                }
            }
            Screen::Menu => {
                let (cw, ch) = l.canvas;
                draw::shade(&mut self.fb, 0, 0, cw, ch, color::BG, 170);
                self.menu.draw(&mut self.fb, MENU.len(), 2, true);
            }
            Screen::Cheats | Screen::Typing => {
                let (cw, ch) = l.canvas;
                draw::shade(&mut self.fb, 0, 0, cw, ch, color::BG, 170);
                let rows = (ch.saturating_sub(80) / draw::line_height(2)).clamp(3, 20);
                self.cheat_menu.min_width = draw::text_width("Remove a code...", 2);
                self.cheat_menu.draw(&mut self.fb, rows, 2, true);
            }
            Screen::Library => self.draw_library(),
            Screen::Picking => {
                if self.machine.is_none() {
                    self.draw_library();
                }
                self.banner("Pick a .gb, .gbc, .gba or .zip file...");
            }
        }
        self.draw_toast();
        &self.fb
    }

    fn draw_picture(&mut self) {
        let l = self.layout;
        let s = l.scale;
        if self.picture.is_none()
            && let Some(m) = &self.machine
        {
            let (w, h) = m.size();
            self.picture = Some(self.scaler.run(m.frame(), w, h, s).to_vec());
        }
        if let Some(p) = &self.picture {
            overlay::picture(&mut self.fb, &l, p, l.size.0 * s, l.size.1 * s);
        }
    }

    fn draw_library(&mut self) {
        let (cw, ch) = self.layout.canvas;
        let top = 24 + self.layout.above as i32;
        draw::fill(&mut self.fb, 0, 0, cw, ch, color::BG);
        let title = "ezgb";
        let big = if ch >= 500 { 6 } else { 4 };
        let tw = draw::text_width(title, big) as i32;
        draw::text(&mut self.fb, (cw as i32 - tw) / 2, top, title, color::ACCENT, big);
        self.library.min_width = (cw * 3 / 4).min(draw::text_width("x", 2) * 40);
        let rows = (ch.saturating_sub(140) / draw::line_height(2)).clamp(3, 14);
        self.library.draw(&mut self.fb, rows, 2, false);
        let sub = "Game Boy and Game Boy Advance emulator";
        let sw = draw::text_width(sub, 2) as i32;
        let below = top + draw::line_height(big) as i32;
        draw::text(&mut self.fb, (cw as i32 - sw) / 2, below, sub, color::DIM, 2);
        if self.library_roms.is_empty() {
            // First run: what to do, under the title.
            let lh = draw::line_height(2) as i32;
            for (i, line) in ["Your games appear here.", "Tap + Add a game and pick", "a .gb, .gbc, .gba or .zip."].iter().enumerate() {
                let w = draw::text_width(line, 2) as i32;
                draw::text(&mut self.fb, (cw as i32 - w) / 2, below + lh * (2 + i as i32), line, color::TEXT, 2);
            }
        }
    }

    fn draw_tips(&mut self) {
        let (cw, ch) = self.layout.canvas;
        draw::shade(&mut self.fb, 0, 0, cw, ch, color::BG, 150);
        let lines: Vec<String> = TIPS.iter().map(|s| s.to_string()).chain(["Tap to play".to_string()]).collect();
        let rows = lines.len();
        let mut card = Menu::new("How to play", lines);
        card.highlight = false;
        card.draw(&mut self.fb, rows, 2, true);
    }

    fn banner(&mut self, msg: &str) {
        let (cw, ch) = self.layout.canvas;
        let tw = draw::text_width(msg, 2);
        let w = (tw + 32).min(cw);
        let h = draw::line_height(2) + 20;
        let (x, y) = (((cw - w) / 2) as i32, ((ch - h) / 2) as i32);
        draw::panel(&mut self.fb, x, y, w, h, false);
        draw::text(&mut self.fb, x + 16, y + 12, msg, color::TEXT, 2);
    }

    fn draw_toast(&mut self) {
        let Some((msg, at)) = &self.toast else { return };
        if at.elapsed() > Duration::from_secs(3) {
            self.toast = None;
            return;
        }
        let msg = msg.clone();
        let (cw, _) = self.layout.canvas;
        let scale = 2;
        let msg = draw::ellipsize(&msg, cw - 40, scale);
        let tw = draw::text_width(&msg, scale);
        let h = draw::line_height(scale) + 12;
        let x = ((cw - (tw + 24).min(cw)) / 2) as i32;
        let y = 12 + self.layout.above as i32;
        draw::panel(&mut self.fb, x, y, tw + 24, h, true);
        draw::text(&mut self.fb, x + 12, y + 6, &msg, color::TEXT, scale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ezgb-android-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A Game Boy program that loops for ever.
    fn tiny_rom(dir: &Path) -> PathBuf {
        let mut bytes = vec![0u8; 0x8000];
        bytes[0x100..0x102].copy_from_slice(&[0x18, 0xfe]);
        let roms = dir.join("roms");
        std::fs::create_dir_all(&roms).unwrap();
        let path = roms.join("tiny.gb");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn gb(app: &mut App) -> &mut ezgb::machine::Machine {
        match app.machine.as_mut().unwrap() {
            Console::Gb(m) => m,
            Console::Gba(_) => panic!("a Game Boy Advance game"),
        }
    }

    fn frames(app: &App) -> u64 {
        app.machine.as_ref().unwrap().frames_run()
    }

    /// A game with a battery, and the app playing it.
    fn battery_game(name: &str) -> (PathBuf, PathBuf, App) {
        let dir = temp_store(name);
        let rom = tiny_rom(&dir);
        let mut bytes = std::fs::read(&rom).unwrap();
        (bytes[0x147], bytes[0x149]) = (0x10, 2); // an MBC3 with a clock
        std::fs::write(&rom, bytes).unwrap();
        let mut app = App::new(dir.clone(), (1200, 540));
        app.settings.tips_seen = true;
        app.boot(&rom, false);
        (dir, rom, app)
    }

    /// The first byte of save RAM, in the running game and in its file.
    fn saved(app: &App, rom: &Path) -> (u8, u8) {
        let file = std::fs::read(app.store.battery(rom)).unwrap();
        (app.machine.as_ref().unwrap().save_ram()[0], file[0])
    }

    #[test]
    fn the_status_bar_moves_the_picture_down_at_once() {
        let (dir, _, mut app) = battery_game("top");
        app.resize((540, 1200));
        app.set_top(50);
        assert!(app.layout.game.1 > 50);
        let y = app.layout.game.1 as usize;
        app.toast = None;
        app.show_touch = false;
        app.machine.as_mut().unwrap().run_frame();
        app.draw();
        assert!(app.fb.as_u32_slice()[..y * 540].iter().all(|&p| p == 0), "nothing under the bar");
        assert_ne!(app.fb.pixel(270, y), 0, "the picture starts right below");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_save_made_just_before_a_reset_is_there_after_it() {
        let (dir, rom, mut app) = battery_game("reset");
        gb(&mut app).cart.sram[0] = 7;
        app.open_menu();
        app.menu_item(MENU.iter().position(|&m| m == "Reset game").unwrap());
        assert_eq!(saved(&app, &rom), (7, 7));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_games_and_back_keeps_the_place_and_the_save() {
        let (dir, rom, mut app) = battery_game("change");
        let other = dir.join("roms").join("other.gb");
        std::fs::copy(&rom, &other).unwrap();
        app.suspend();
        gb(&mut app).cart.sram[0] = 7;
        app.machine.as_mut().unwrap().run_frame();
        app.boot(&other, true);
        assert_eq!(gb(&mut app).cart.sram[0], 0, "each game has its own");
        app.boot(&rom, true);
        assert_eq!(saved(&app, &rom), (7, 7));
        assert_eq!(frames(&app), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_newer_than_the_place_kept_wins() {
        let (dir, rom, mut app) = battery_game("crash");
        app.machine.as_mut().unwrap().run_frame();
        app.suspend();
        // Nothing newer: go on from there.
        let mut app = App::new(dir.clone(), (1200, 540));
        assert_eq!(frames(&app), 1);
        // A save, and then the phone dies.
        std::thread::sleep(Duration::from_millis(20));
        gb(&mut app).cart.sram[0] = 7;
        app.flush_battery(false);
        drop(app);
        let app = App::new(dir.clone(), (1200, 540));
        assert_eq!(saved(&app, &rom), (7, 7));
        assert_eq!(frames(&app), 0, "from the title, with the save");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_that_could_not_be_written_is_tried_again() {
        let (dir, rom, mut app) = battery_game("full");
        // A file where the folder should be.
        std::fs::write(dir.join("saves"), b"").unwrap();
        gb(&mut app).cart.sram[0] = 7;
        app.flush_battery(false);
        std::fs::remove_file(dir.join("saves")).unwrap();
        app.flush_battery(false);
        assert_eq!(saved(&app, &rom), (7, 7));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_file_that_does_not_fit_is_kept_aside() {
        let (dir, rom, mut app) = battery_game("misfit");
        let file = app.store.battery(&rom);
        for n in [1u8, 2] {
            app.machine = None;
            write_file(&file, &[n; 100]).unwrap();
            app.boot(&rom, false);
            gb(&mut app).cart.sram[0] = 7;
            app.flush_battery(false);
            assert_eq!(saved(&app, &rom), (7, 7));
            assert_eq!(std::fs::read(file.with_extension(format!("sav.old{n}"))).unwrap(), [n; 100]);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cheats_are_asked_for_used_and_kept() {
        let (dir, rom, mut app) = battery_game("cheats");
        app.open_menu();
        app.menu_item(MENU.iter().position(|&m| m == "Cheats").unwrap());
        app.draw();
        app.key(Key::South, true);
        let ask = |code: &str, name: &str| Request::AskCheat { code: code.into(), name: name.into() };
        assert_eq!(app.take_requests(), [ask("", "")]);
        assert!(app.waiting_for_cheat());
        app.draw();
        // A mistyped code comes back to be put right.
        app.typed_cheat(Some(("01450".into(), "Lives".into())));
        assert_eq!(app.take_requests(), [ask("01450", "Lives")]);
        assert!(app.toast.is_some());
        app.typed_cheat(Some(("014523C1".into(), "Lives".into())));
        assert_eq!(app.cheat_menu.items[0], "[x] Lives");
        assert!(app.toast.is_none());
        app.machine.as_mut().unwrap().run_frame();
        assert_eq!(gb(&mut app).wram[0x123], 0x45);
        // Cancelling changes nothing, and Back leaves.
        app.typed_cheat(None);
        assert_eq!(app.screen, Screen::Cheats);
        app.key(Key::Back, true);
        assert_eq!(app.screen, Screen::Menu);
        // Still there after a reset, and in the next launch.
        app.boot(&rom, false);
        app.suspend();
        let mut app = App::new(dir.clone(), (540, 1200));
        assert_eq!(app.cheats.codes().len(), 1);
        gb(&mut app).wram[0x123] = 0;
        app.machine.as_mut().unwrap().run_frame();
        assert_eq!(gb(&mut app).wram[0x123], 0x45);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Writes what the screen looks like to PPM files, for a look by eye:
    /// `EZGB_PREVIEW_ROM=game.gb EZGB_PREVIEW_OUT=dir cargo test preview -- --ignored`.
    #[test]
    #[ignore]
    fn preview() {
        let (Ok(rom), Ok(out)) = (std::env::var("EZGB_PREVIEW_ROM"), std::env::var("EZGB_PREVIEW_OUT")) else {
            return;
        };
        let out = PathBuf::from(out);
        for (name, canvas) in [("landscape", (1200, 540)), ("portrait", (540, 1200))] {
            let dir = temp_store(name);
            let mut app = App::new(dir.clone(), canvas);
            let ppm = |app: &mut App, tag: &str| {
                let fb = app.draw();
                let mut bytes = format!("P6 {} {} 255\n", fb.width(), fb.height()).into_bytes();
                for &p in fb.as_u32_slice() {
                    bytes.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
                }
                std::fs::write(out.join(format!("{name}-{tag}.ppm")), bytes).unwrap();
            };
            ppm(&mut app, "library-empty");
            let copy = dir.join("roms").join("A Game").with_extension(Path::new(&rom).extension().unwrap());
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            std::fs::copy(&rom, &copy).unwrap();
            app.boot(&copy, false);
            for _ in 0..1500 {
                app.machine.as_mut().unwrap().run_frame();
            }
            app.picture = None;
            app.toast = None;
            ppm(&mut app, "tips");
            app.close_tips();
            app.set_speed(4);
            let d = app.layout.dpad;
            app.touch(Touch::Down { id: 1, x: d.x + d.r * 0.8, y: d.y });
            let a = app.layout.a;
            app.touch(Touch::Down { id: 2, x: a.x, y: a.y });
            ppm(&mut app, "playing");
            app.open_menu();
            ppm(&mut app, "menu");
            app.cheats = Cheats::from_text("01FF16D0 Always 99 lives\n[ ] 0A1-B9F\n", false);
            app.show_cheats();
            ppm(&mut app, "cheats");
            app.menu_item(MENU.iter().position(|&m| m == "Change game").unwrap());
            ppm(&mut app, "library");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Time per frame of running and drawing: `cargo test --release frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn frame_cost() {
        for canvas in [(540, 1200), (1200, 540)] {
            let dir = temp_store("cost");
            let rom = tiny_rom(&dir);
            let mut app = App::new(dir.clone(), canvas);
            app.settings.tips_seen = true;
            app.boot(&rom, false);
            let n = 600;
            let (mut run, mut draw) = (Duration::ZERO, Duration::ZERO);
            for _ in 0..n {
                let t = Instant::now();
                app.machine.as_mut().unwrap().run_frame();
                app.picture = None;
                run += t.elapsed();
                let t = Instant::now();
                app.draw();
                draw += t.elapsed();
            }
            println!("{canvas:?}: run {:?}/frame, draw {:?}/frame", run / n, draw / n);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn first_launch_shows_the_library_and_open_asks_for_the_picker() {
        let dir = temp_store("first");
        let mut app = App::new(dir.clone(), (1200, 540));
        assert_eq!(app.screen, Screen::Library);
        app.draw();
        // Choosing "+ Add a game..." with a pad.
        assert!(app.key(Key::South, true));
        assert_eq!(app.take_requests(), [Request::OpenPicker]);
        assert!(app.waiting_for_picker());
        app.picked(Picked::Cancelled);
        assert_eq!(app.screen, Screen::Library);
        // Back with no game lets the system close the app.
        assert!(!app.key(Key::Back, true));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picked_rom_plays_and_is_resumed_next_launch() {
        let dir = temp_store("resume");
        let rom = tiny_rom(&dir);
        let mut app = App::new(dir.clone(), (540, 1200));
        app.key(Key::South, true);
        app.take_requests();
        app.picked(Picked::File(rom.clone()));
        // The first game opens with the "How to play" card; a tap closes it
        // for good.
        assert!(!app.playing());
        app.draw();
        app.touch(Touch::Down { id: 1, x: 10.0, y: 10.0 });
        app.touch(Touch::Up { id: 1, x: 10.0, y: 10.0 });
        assert!(app.playing());
        std::thread::sleep(Duration::from_millis(60));
        app.tick();
        let before = frames(&app);
        assert!(before > 0);
        app.draw();
        app.suspend();
        assert!(app.store.resume(&rom).exists());

        let app = App::new(dir.clone(), (540, 1200));
        assert!(app.playing(), "boots the last game, without the card");
        assert_eq!(frames(&app), before, "where it was left");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_that_is_not_a_rom_is_refused_and_removed() {
        let dir = temp_store("junk");
        let junk = dir.join("roms").join("notes.gb");
        std::fs::create_dir_all(junk.parent().unwrap()).unwrap();
        std::fs::write(&junk, b"hello").unwrap();
        let mut app = App::new(dir.clone(), (1200, 540));
        app.key(Key::South, true);
        app.picked(Picked::File(junk.clone()));
        assert!(!app.playing());
        assert!(!junk.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn touch_buttons_reach_the_controller_and_the_menu_button_pauses() {
        let dir = temp_store("touch");
        let rom = tiny_rom(&dir);
        let mut app = App::new(dir.clone(), (1200, 540));
        app.settings.tips_seen = true;
        app.boot(&rom, false);
        let a = app.layout.a;
        app.touch(Touch::Down { id: 1, x: a.x, y: a.y });
        assert_eq!(app.pad(), key::A);
        let d = app.layout.dpad;
        app.touch(Touch::Down { id: 2, x: d.x + d.r * 0.8, y: d.y });
        assert_eq!(app.pad(), key::A | key::RIGHT);
        app.touch(Touch::Up { id: 1, x: a.x, y: a.y });
        assert_eq!(app.pad(), key::RIGHT);
        let m = app.layout.menu;
        app.touch(Touch::Down { id: 3, x: (m.x + 4) as f32, y: (m.y + 4) as f32 });
        assert_eq!(app.screen, Screen::Menu);
        assert_eq!(app.pad(), 0, "opening the menu lets go of everything");
        // Back resumes and leaves the touch controls; a gamepad hides them.
        app.key(Key::Back, true);
        assert!(app.playing());
        assert!(app.show_touch);
        app.key(Key::South, true);
        app.key(Key::North, true);
        app.key(Key::L, true);
        assert_eq!(app.pad(), key::B | key::A | key::L);
        assert!(!app.show_touch);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_state_leaves_the_game_alone() {
        let dir = temp_store("damaged");
        let rom = tiny_rom(&dir);
        let mut app = App::new(dir.clone(), (1200, 540));
        app.boot(&rom, false);
        let mut bytes = gb(&mut app).save();
        gb(&mut app).wram[7] = 7;
        let m = app.machine.as_mut().unwrap();
        let before = m.save();
        bytes.truncate(bytes.len() - 5);
        let file = dir.join("cut.state");
        std::fs::write(&file, bytes).unwrap();
        assert!(load_state(m, &file).is_err());
        assert!(m.save() == before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_speed_button_steps_through_the_speeds() {
        let dir = temp_store("speed");
        let rom = tiny_rom(&dir);
        let mut app = App::new(dir.clone(), (540, 1200));
        app.settings.tips_seen = true;
        app.boot(&rom, false);
        let f = app.layout.fast;
        let (x, y) = ((f.x + 4) as f32, (f.y + 4) as f32);
        let mut seen = vec![app.speed];
        for id in 0..4 {
            app.touch(Touch::Down { id, x, y });
            app.touch(Touch::Up { id, x, y });
            seen.push(app.speed);
        }
        assert_eq!(seen, [1, 2, 4, 8, 1]);
        assert_eq!(app.pad(), 0, "the speed button is not a game button");
        // A trigger does the same; a new game starts at normal.
        app.key(Key::Speed, true);
        assert_eq!(app.speed, 2);
        app.boot(&rom, false);
        assert_eq!(app.speed, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_game_at_normal_speed_follows_the_screen() {
        let dir = temp_store("screen");
        let rom = tiny_rom(&dir);
        let mut app = App::new(dir.clone(), (540, 1200));
        app.settings.tips_seen = true;
        app.boot(&rom, false);
        let mut at = 0;
        let mut refresh = |app: &mut App, n: u32| {
            for _ in 0..n {
                at += 16_666_667;
                app.refreshed(at);
            }
        };
        refresh(&mut app, 20);
        assert!(app.follows_screen());
        app.tick();
        // One frame to a refresh, whatever the time, and none between.
        for _ in 0..30 {
            let before = frames(&app);
            refresh(&mut app, 1);
            assert!(app.tick());
            assert!(!app.tick());
            assert_eq!(frames(&app), before + 1);
        }
        // Faster than that it goes by the clock; then back.
        app.step_speed();
        refresh(&mut app, 1);
        assert!(!app.follows_screen());
        app.set_speed(1);
        refresh(&mut app, 1);
        assert!(app.follows_screen());
        // A screen that says no more does not stop the game.
        std::thread::sleep(Duration::from_millis(300));
        app.tick();
        assert!(!app.follows_screen());
        std::thread::sleep(Duration::from_millis(40));
        assert!(app.tick());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_menu_saves_and_loads_state_and_cycles_the_filter() {
        let dir = temp_store("menu");
        let rom = tiny_rom(&dir);
        let mut app = App::new(dir.clone(), (1200, 540));
        app.settings.tips_seen = true;
        app.boot(&rom, false);
        app.open_menu();
        app.menu_item(1);
        assert!(app.store.state(&rom).exists());
        app.open_menu();
        let filter = MENU.iter().position(|&m| m == "Filter").unwrap();
        app.menu_item(filter);
        assert_eq!(app.settings.filter, Filter::ALL[1]);
        app.menu_item(2);
        assert!(app.playing());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_layout_follows_the_console() {
        let dir = temp_store("consoles");
        let rom = tiny_rom(&dir);
        let mut app = App::new(dir.clone(), (1200, 540));
        app.settings.tips_seen = true;
        app.boot(&rom, false);
        assert_eq!((app.layout.size, app.layout.shoulders), ((160, 144), false));
        app.draw();
        let mut bytes = vec![0u8; 0x400];
        bytes[..4].copy_from_slice(&0xeaff_fffe_u32.to_le_bytes());
        // Called the same, and with a save, a state and cheats of its own.
        let advance = rom.with_extension("gba");
        std::fs::write(&advance, bytes).unwrap();
        app.boot(&advance, true);
        assert_eq!((app.layout.size, app.layout.shoulders), ((240, 160), true));
        assert!(app.playing());
        app.draw();
        app.resize((540, 1200));
        assert_eq!(app.layout.size, (240, 160));
        app.draw();
        app.boot(&rom, true);
        assert_eq!(app.layout.size, (160, 144));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_clock_in_the_cartridge_goes_on_while_the_app_is_away() {
        let (dir, rom, mut app) = battery_game("clock");
        gb(&mut app).run_frame();
        app.suspend();
        let minutes = |app: &App| match app.machine.as_ref().unwrap().battery(0) {
            Some(data) => data[0x2004],
            None => panic!("no battery"),
        };
        app.away = app.away.unwrap().checked_sub(Duration::from_secs(300));
        app.resume();
        assert_eq!(minutes(&app), 5);
        app.suspend();
        // The phone was off for an hour.
        for file in [app.store.battery(&rom), app.store.resume(&rom)] {
            let then = std::time::SystemTime::now() - Duration::from_secs(600);
            std::fs::File::options().append(true).open(file).unwrap().set_modified(then).unwrap();
        }
        let app = App::new(dir.clone(), (1200, 540));
        assert_eq!((frames(&app), minutes(&app)), (1, 15));
        let _ = std::fs::remove_dir_all(dir);
    }
}

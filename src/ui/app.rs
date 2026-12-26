//! The windowed front end: launcher, ROM browser, the running game with a
//! status bar, and the pause menu.
//!
//! [`App`] is everything but the window: keys, mouse and pad state go in, a
//! 512x448 surface comes out, so it is tested without a display. The game is
//! in the middle of it: 160x144 three times as large for a Game Boy game,
//! 240x160 doubled for a Game Boy Advance one. [`run`] owns the window, the gamepads and the sound.
//! At window scale 2 and up the surface is shown at twice the size, with the
//! game's pixels replaced by the picture filter's output (see [`compose`]);
//! minifb does the rest.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Scale, Window, WindowOptions};
use super::audio::Sound;
use super::gamepad::Gamepads;
use super::pad::{self, PadButtons};
use super::{config::{self, Config}, draw::{self, color}, widgets::{Browser, Event, Menu, Pick, UiKey}};
use crate::cheat::{Cheats, Choice};
use crate::console::{Console, Pad, unix_time};
use crate::fb::Framebuffer;
use crate::frame::Frame;
use crate::gba::key;
use crate::pace::{GB_FPS, Pacer, next_speed, speed_label};
use crate::rewind::Rewind;
use crate::video::{Filter, Scaler};

const W: usize = 512;
const H: usize = 448;
/// Save slots per game.
const SLOTS: usize = 4;
/// How far menus darken the game behind them.
const DIM: u32 = 110;
/// How long a message stays up.
const MESSAGE_TIME: Duration = Duration::from_secs(5);
/// How often changed save RAM is written while playing.
const BATTERY_EVERY: Duration = Duration::from_secs(2);

fn human_age(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn cap_label(cap: u32) -> String {
    match cap {
        0 => "off".into(),
        60 => "60 (real time)".into(),
        n => format!("{n} ({:.1}x)", n as f64 / GB_FPS),
    }
}

/// The window's size at `scale`.
fn size_label(scale: u32) -> String {
    format!("Window size: {}x{}", W * scale as usize, H * scale as usize)
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// What a launcher item does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Launch { Browse, Recent(PathBuf), LoadState, Size, Filter, Controls, Quit }

/// What a pause-menu item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pause { Resume, Reset, Save, Load, Screenshot, Status, Sound, Speed, Cap, Size, Filter, Cheats, Controls, Launcher, Quit }

/// The pause menu, in order.
const PAUSE: [Pause; 15] = [
    Pause::Resume, Pause::Save, Pause::Load, Pause::Cheats, Pause::Screenshot, Pause::Speed, Pause::Filter, Pause::Size,
    Pause::Sound, Pause::Status, Pause::Cap, Pause::Controls, Pause::Reset, Pause::Launcher, Pause::Quit,
];

enum Screen { Launcher, Browser(Box<Browser>), Running, Paused, Slots { save: bool }, Help, Cheats, TypeCheat(String) }

/// One thing the player did in a menu.
#[derive(Clone, Copy)]
enum Input { Key(UiKey), Mouse { x: i32, y: i32, clicked: bool } }

impl Input {
    fn menu(self, menu: &mut Menu) -> Event {
        match self {
            Input::Key(k) => menu.key(k),
            Input::Mouse { x, y, clicked } => menu.mouse(x, y, clicked),
        }
    }
    fn browser(self, browser: &mut Browser) -> Pick {
        match self {
            Input::Key(k) => browser.key(k),
            Input::Mouse { x, y, clicked } => browser.mouse(x, y, clicked),
        }
    }
}

struct App {
    screen: Screen,
    machine: Option<Console>,
    rom_path: Option<PathBuf>,
    launcher: Menu,
    launch: Vec<Launch>,
    pause: Menu,
    slots: Menu,
    cheats: Cheats,
    cheat_menu: Menu,
    /// Where the browser starts.
    directory: PathBuf,
    cfg: Config,
    /// Where settings, saves, states, screenshots and cheat lists go.
    home: PathBuf,
    message: String,
    message_at: Instant,
    quit: bool,
    rewind: Rewind,
    /// Reused sample buffer for the audio of the last [`App::emulate`].
    sample_buf: Vec<i16>,
    /// Holds emulation to the frame-rate cap times the speed.
    pacer: Pacer,
    /// Speed multiplier chosen with F or the pause menu: 1, 2, 4 or 8.
    boost: u32,
    /// Tab and R (or the triggers) on the last tick.
    fast: bool,
    rewinding: bool,
    /// Save RAM as it was last loaded or written.
    battery: Vec<u8>,
    battery_at: Instant,
    /// Frames per second for the status bar, and its count so far.
    rate: f64,
    rate_at: Instant,
    rate_frames: u64,
}
impl App {
    #[cfg(test)]
    fn new(home: PathBuf) -> Self {
        Self::with_config(home.clone(), Config::default(), home)
    }
    fn with_config(directory: PathBuf, cfg: Config, home: PathBuf) -> Self {
        let now = Instant::now();
        let mut app = Self {
            screen: Screen::Launcher, machine: None, rom_path: None,
            launcher: Menu::new("Start", Vec::new()), launch: Vec::new(),
            pause: Menu::new("Paused", Vec::new()),
            slots: Menu::new("Save state", Vec::new()),
            cheats: Cheats::default(), cheat_menu: Menu::new("Cheats", Vec::new()),
            directory, home, message: String::new(), message_at: now, quit: false,
            rewind: Rewind::new(), sample_buf: Vec::new(),
            pacer: Pacer::new(cfg.fps()), boost: 1, fast: false, rewinding: false,
            battery: Vec::new(), battery_at: now,
            rate: 0.0, rate_at: now, rate_frames: 0, cfg,
        };
        app.pause.min_width = draw::text_width("Window size: 2048x1792", 2);
        app.refresh_launcher();
        app.refresh_pause();
        app
    }
    fn say(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.message_at = Instant::now();
    }
    /// Rebuild the launcher: the last game, browse, the games before it, settings.
    fn refresh_launcher(&mut self) {
        let mut items = Vec::new();
        let mut recent = self.cfg.recent.iter();
        match recent.next() {
            Some(last) => {
                items.push((format!("Play {}", name_of(last)), Launch::Recent(last.clone())));
                items.push(("Browse for a game...".into(), Launch::Browse));
            }
            None => items.push(("Choose a game...".into(), Launch::Browse)),
        }
        items.extend(recent.map(|p| (format!("  {}", name_of(p)), Launch::Recent(p.clone()))));
        if !self.cfg.recent.is_empty() {
            items.push(("Load state...".into(), Launch::LoadState));
        }
        items.extend([
            (size_label(self.cfg.scale), Launch::Size),
            (format!("Filter: {}", self.cfg.filter.label()), Launch::Filter),
            ("Controls".into(), Launch::Controls),
            ("Quit".into(), Launch::Quit),
        ]);
        let (labels, actions) = items.into_iter().unzip();
        self.launcher.set_items(labels);
        self.launch = actions;
    }
    fn refresh_pause(&mut self) {
        let labels = PAUSE.iter().map(|item| match item {
            Pause::Resume => "Resume".into(),
            Pause::Reset => "Reset game".into(),
            Pause::Save => "Save state...".into(),
            Pause::Load => "Load state...".into(),
            Pause::Screenshot => "Screenshot".into(),
            Pause::Status => format!("Status bar: {}", on_off(self.cfg.status)),
            Pause::Sound => format!("Sound: {}", on_off(self.cfg.sound)),
            Pause::Speed => format!("Speed: {}", speed_label(self.boost)),
            Pause::Cap => format!("FPS cap: {}", cap_label(self.cfg.fps_cap)),
            Pause::Size => size_label(self.cfg.scale),
            Pause::Filter => format!("Filter: {}", self.cfg.filter.label()),
            Pause::Cheats => "Cheats...".into(),
            Pause::Controls => "Controls".into(),
            Pause::Launcher => "Return to launcher".into(),
            Pause::Quit => "Quit".into(),
        }).collect();
        self.pause.set_items(labels);
    }
    fn persist(&self) -> Result<(), String> {
        let path = self.home.join("ui.conf");
        self.cfg.save_to(&path).map_err(|e| format!("{}: {e}", path.display()))
    }
    /// A setting changed: save it and show it in the menus.
    fn changed(&mut self) {
        if let Err(e) = self.persist() {
            self.say(format!("Settings not saved: {e}"));
        }
        self.refresh_launcher();
        self.refresh_pause();
    }
    fn next_size(&mut self) {
        // 8 is accepted from the settings file, but no screen shows it.
        self.cfg.scale = match self.cfg.scale { 1 => 2, 2 => 4, _ => 1 };
        self.changed();
    }
    fn next_filter(&mut self) {
        self.cfg.filter = self.cfg.filter.next();
        self.changed();
    }
    /// Run at `boost` times the frame-rate cap (no cap stays no cap).
    fn set_boost(&mut self, boost: u32) {
        self.boost = boost;
        self.pacer.set_fps(self.cfg.fps() * boost as f64);
        self.refresh_pause();
    }
    /// Start the game at `path`. On failure the one running goes on.
    fn load(&mut self, path: &Path) -> Result<(), String> {
        let bytes = crate::romzip::read(path)?;
        let mut machine = Console::from_image(path, &bytes)?;
        self.leave_game()?;
        // A save or list that cannot be read must not be replaced by an empty one.
        machine.set_clock(unix_time());
        let file = file_for(&self.home, "saves", path, ".sav");
        if let Some(data) = read_kept(&file, path)? {
            match machine.load_battery(&data, unix_time()) {
                // An old one may belong to the other console's game.
                Err(e) if file.exists() => return Err(format!("{}: {e}", file.display())),
                _ => {}
            }
        }
        let file = file_for(&self.home, "cheats", path, ".cheats");
        let list = read_kept(&file, path)?.unwrap_or_default();
        self.cheats = Cheats::from_text(&String::from_utf8_lossy(&list), machine.is_gba());
        machine.set_cheats(&self.cheats.codes());
        self.rewind.clear();
        self.battery = machine.save_ram().to_vec();
        self.machine = Some(machine);
        self.rom_path = Some(path.to_path_buf());
        // Every game starts at normal speed.
        self.set_boost(1);
        // Store absolute paths so the list and the browser still find them
        // if the next launch starts in another directory.
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.cfg.remember(&abs);
        if let Some(dir) = abs.parent().filter(|d| !d.as_os_str().is_empty()) {
            self.directory = dir.to_path_buf();
            self.cfg.last_dir = Some(dir.to_path_buf());
        }
        self.launcher.selected = 0;
        self.message.clear();
        self.screen = Screen::Running;
        self.changed();
        Ok(())
    }
    /// Write the game's save RAM if it changed since it was last on the disk.
    fn flush_battery(&mut self) -> Result<(), String> {
        self.battery_at = Instant::now();
        if self.machine.as_ref().is_some_and(|m| m.save_ram() != self.battery) {
            self.write_battery()?;
        }
        Ok(())
    }
    fn write_battery(&mut self) -> Result<(), String> {
        if let (Some(m), Some(path)) = (&self.machine, &self.rom_path) && let Some(data) = m.battery(unix_time()) {
            write(&file_for(&self.home, "saves", path, ".sav"), &data)?;
            self.battery = m.save_ram().to_vec();
        }
        Ok(())
    }
    /// The game is about to end: write what it must keep. The clock of a
    /// cartridge that has one goes on from here.
    fn leave_game(&mut self) -> Result<(), String> {
        if self.machine.as_ref().is_some_and(|m| m.has_clock() && m.frames_run() > 0) {
            return self.write_battery();
        }
        self.flush_battery()
    }
    fn show_cheats(&mut self) {
        self.cheat_menu.title = self.cheats.title().into();
        self.cheat_menu.set_items(self.cheats.items());
        self.screen = Screen::Cheats;
    }
    /// The list changed: use it, keep it and show it.
    fn cheats_changed(&mut self) {
        self.message.clear(); // "Not a code" has been put right.
        if let (Some(m), Some(path)) = (&mut self.machine, &self.rom_path) {
            m.set_cheats(&self.cheats.codes());
            if let Err(e) = write(&file_for(&self.home, "cheats", path, ".cheats"), self.cheats.to_text().as_bytes()) {
                self.say(format!("Cheats not saved: {e}"));
            }
        }
        self.show_cheats();
    }
    /// A letter typed while a new cheat is asked for.
    fn typed(&mut self, c: char) {
        if let Screen::TypeCheat(text) = &mut self.screen && text.len() < 60 { text.push(c); }
    }
    fn slot_path(&self, slot: usize) -> Option<PathBuf> {
        let path = self.rom_path.as_ref()?;
        Some(file_for(&self.home, "states", path, &format!("-slot{slot}.state")))
    }

    /// Fill the slot menu with each slot's age (or "empty") and show it.
    fn refresh_slots(&mut self, save: bool) {
        self.slots.title = if save { "Save state" } else { "Load state" }.into();
        let items = (1..=SLOTS)
            .map(|s| {
                match self.slot_path(s).and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok()) {
                    Some(t) => {
                        let age = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
                        format!("Slot {s}   saved {} ago", human_age(age))
                    }
                    None => format!("Slot {s}   (empty)"),
                }
            })
            .collect();
        self.slots.set_items(items);
        self.screen = Screen::Slots { save };
    }

    fn save_slot(&mut self, slot: usize) -> Result<(), String> {
        let m = self.machine.as_ref().ok_or("no game loaded")?;
        let path = self.slot_path(slot).ok_or("no ROM path")?;
        write(&path, &m.save())
    }

    fn load_slot(&mut self, slot: usize) -> Result<(), String> {
        let path = self.slot_path(slot).ok_or("no ROM path")?;
        let data = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("Slot {slot} is empty")),
            r => r.map_err(|e| format!("{}: {e}", path.display()))?,
        };
        let m = self.machine.as_mut().ok_or("no game loaded")?;
        m.load(&data)?;
        self.rewind.clear();
        Ok(())
    }

    /// Save or load a slot and say how it went; true when it worked.
    fn use_slot(&mut self, save: bool, slot: usize) -> bool {
        let r = if save { self.save_slot(slot) } else { self.load_slot(slot) };
        let ok = r.is_ok();
        self.say(match r {
            Ok(()) => format!("{} slot {slot}", if save { "Saved" } else { "Loaded" }),
            Err(e) => e,
        });
        ok
    }

    fn screenshot(&mut self) {
        let r = (|| {
            let m = self.machine.as_ref().ok_or("no game loaded")?;
            let rom = self.rom_path.as_ref().ok_or("no ROM path")?;
            // The first number not taken yet.
            let file = (0u64..)
                .map(|i| file_for(&self.home, "screens", rom, &format!("-{i}.png")))
                .find(|f| !f.exists())
                .ok_or("too many screenshots")?;
            std::fs::create_dir_all(self.home.join("screens")).map_err(|e| format!("screens: {e}"))?;
            Frame::from_pixels(m.frame().to_vec(), m.size().0, m.frames_run()).write_png(&file, 1)?;
            Ok::<_, String>(format!("Screenshot: {}", file.display()))
        })();
        self.say(r.unwrap_or_else(|e| format!("Screenshot failed: {e}")));
    }

    /// Start a game from the launcher; one that vanished or broke is dropped
    /// from the list.
    fn launch_recent(&mut self, path: &Path) -> bool {
        let Err(e) = self.load(path) else { return true };
        self.cfg.recent.retain(|r| r != path);
        self.changed();
        self.say(e);
        self.screen = Screen::Launcher;
        false
    }

    fn key(&mut self, key: UiKey) {
        self.input(Input::Key(key));
    }

    fn input(&mut self, input: Input) {
        let screen = std::mem::replace(&mut self.screen, Screen::Launcher);
        match screen {
            Screen::Launcher => {
                if let Event::Activate(i) = input.menu(&mut self.launcher) {
                    match self.launch.get(i).cloned() {
                        Some(Launch::Browse) => {
                            let browser = Browser::new("Choose a game (.gb, .gbc, .gba or .zip)", &self.directory);
                            self.screen = Screen::Browser(Box::new(browser.only(&["gb", "gbc", "gba", "zip"])));
                        }
                        Some(Launch::Recent(path)) => { self.launch_recent(&path); }
                        Some(Launch::LoadState) => {
                            if let Some(path) = self.cfg.recent.first().cloned() && self.launch_recent(&path) {
                                self.refresh_slots(false);
                            }
                        }
                        Some(Launch::Size) => self.next_size(),
                        Some(Launch::Filter) => self.next_filter(),
                        Some(Launch::Controls) => self.screen = Screen::Help,
                        Some(Launch::Quit) | None => self.quit = true,
                    }
                }
            }
            Screen::Browser(mut browser) => {
                let ev = input.browser(&mut browser);
                let dir = browser.dir.clone();
                // Navigating is remembered in memory as you go; it is written
                // when you leave the browser (or the window) so that a long
                // browse is one write, not one per key.
                self.directory = dir.clone();
                self.cfg.last_dir = Some(dir);
                match ev {
                    Pick::File(path) => {
                        if let Err(e) = self.load(&path) {
                            self.say(e);
                            // Stay in the folder so another file can be picked.
                            self.screen = Screen::Browser(browser);
                            if let Err(e) = self.persist() {
                                self.say(format!("Settings not saved: {e}"));
                            }
                        }
                    }
                    Pick::Cancel => {
                        if let Err(e) = self.persist() {
                            self.say(format!("Settings not saved: {e}"));
                        }
                        self.screen = Screen::Launcher;
                    }
                    Pick::None => self.screen = Screen::Browser(browser),
                }
            }
            Screen::Running => {
                self.screen = Screen::Running;
                if let Input::Key(UiKey::Escape) = input {
                    self.pause.selected = 0;
                    self.screen = Screen::Paused;
                }
            }
            Screen::Paused => {
                self.screen = Screen::Paused;
                match input.menu(&mut self.pause) {
                    Event::Cancel => self.resume(),
                    Event::Activate(i) => if let Some(&item) = PAUSE.get(i) { self.pause_item(item) },
                    Event::None => {}
                }
            }
            Screen::Slots { save } => {
                match input.menu(&mut self.slots) {
                    Event::Activate(i) => {
                        if self.use_slot(save, i + 1) && !save { self.resume(); } else { self.refresh_slots(save); }
                    }
                    Event::Cancel => self.screen = Screen::Paused,
                    Event::None => self.screen = Screen::Slots { save },
                }
            }
            Screen::Cheats => {
                match input.menu(&mut self.cheat_menu) {
                    Event::Activate(i) => match self.cheats.choose(i) {
                        Choice::Changed => self.cheats_changed(),
                        Choice::Add => self.screen = Screen::TypeCheat(String::new()),
                        Choice::Nothing => self.show_cheats(),
                    },
                    Event::Cancel => if self.cheats.back() { self.show_cheats() } else { self.screen = Screen::Paused },
                    Event::None => self.screen = Screen::Cheats,
                }
            }
            Screen::TypeCheat(mut text) => match input {
                Input::Key(UiKey::Escape) => self.show_cheats(),
                Input::Key(UiKey::Enter) => {
                    match self.cheats.add_line(&text) {
                        Ok(()) => self.cheats_changed(),
                        Err(e) => { self.say(e); self.screen = Screen::TypeCheat(text); }
                    }
                }
                Input::Key(UiKey::Back) => { text.pop(); self.screen = Screen::TypeCheat(text); }
                _ => self.screen = Screen::TypeCheat(text),
            },
            Screen::Help => {
                let close = matches!(input, Input::Key(_) | Input::Mouse { clicked: true, .. });
                self.screen = match (close, self.machine.is_some()) {
                    (false, _) => Screen::Help,
                    (true, true) => Screen::Paused,
                    (true, false) => Screen::Launcher,
                };
            }
        }
    }

    fn resume(&mut self) {
        self.pacer.reset();
        self.screen = Screen::Running;
    }

    fn pause_item(&mut self, item: Pause) {
        match item {
            Pause::Resume => self.resume(),
            Pause::Reset => {
                self.rewind.clear();
                if let Some(m) = &mut self.machine { m.reset(); }
                self.resume();
            }
            Pause::Save => self.refresh_slots(true),
            Pause::Load => self.refresh_slots(false),
            Pause::Screenshot => self.screenshot(),
            Pause::Status => { self.cfg.status = !self.cfg.status; self.changed(); }
            Pause::Sound => { self.cfg.sound = !self.cfg.sound; self.changed(); }
            Pause::Speed => self.set_boost(next_speed(self.boost)),
            Pause::Cap => {
                self.cfg.fps_cap = self.cfg.next_fps_cap();
                self.set_boost(self.boost);
                self.changed();
            }
            Pause::Size => self.next_size(),
            Pause::Filter => self.next_filter(),
            Pause::Cheats => { self.cheats.open(); self.cheat_menu.selected = 0; self.show_cheats(); }
            Pause::Controls => self.screen = Screen::Help,
            Pause::Launcher => match self.leave_game() {
                Ok(()) => {
                    self.rewind.clear();
                    self.machine = None;
                    self.rom_path = None;
                    self.screen = Screen::Launcher;
                }
                Err(e) => self.say(e),
            },
            Pause::Quit => match self.leave_game() { Ok(()) => self.quit = true, Err(e) => self.say(e) },
        }
    }

    /// A front-end key pressed while the game runs.
    fn hotkey(&mut self, key: Key) {
        match key {
            Key::Escape | Key::P => self.key(UiKey::Escape),
            Key::F5 => { self.use_slot(true, 1); }
            Key::F9 => { self.use_slot(false, 1); }
            Key::F12 => self.screenshot(),
            Key::F2 => {
                self.next_filter();
                self.say(format!("Filter: {}", self.cfg.filter.label()));
            }
            Key::F => {
                self.set_boost(next_speed(self.boost));
                let sound = if self.boost > 1 { " (sound off)" } else { "" };
                self.say(format!("Speed: {}{sound}", speed_label(self.boost)));
            }
            _ => {}
        }
    }

    /// Run one frame with the buttons in `pad` held.
    fn step(&mut self, pad: Pad) {
        let Some(m) = &mut self.machine else { return; };
        self.rewind.record(m, pad);
        m.set_pad(pad);
        m.run_frame();
        m.drain_into(&mut self.sample_buf);
    }

    /// One window tick: the frames that are due, within `budget`. `fast` runs
    /// flat out for the whole budget; `rewind` goes back one frame, and wins
    /// when both are held. The sound is in [`App::samples`] afterwards.
    fn emulate(&mut self, pad: Pad, fast: bool, rewind: bool, budget: Duration) {
        self.sample_buf.clear();
        let fast = fast && !rewind;
        if (self.fast && !fast) || (self.rewinding && !rewind) {
            // The skipped time is neither owed nor owing.
            self.pacer.reset();
        }
        (self.fast, self.rewinding) = (fast, rewind);
        // Sped-up sound would only pile up behind the picture: make none.
        let audible = self.audible();
        if let Some(m) = &mut self.machine { m.set_capture(audible); }
        let started = Instant::now();
        let mut ran = 0;
        if rewind {
            if let Some(m) = &mut self.machine { self.rewind.step_back(m); }
        } else {
            let due = if fast { u64::MAX } else { self.pacer.due() };
            while ran < due && (ran == 0 || started.elapsed() < budget) {
                self.step(pad);
                ran += 1;
            }
            if !fast { self.pacer.ran(ran); }
        }
        if !audible { self.sample_buf.clear(); }
        if self.battery_at.elapsed() >= BATTERY_EVERY && let Err(e) = self.flush_battery() {
            self.say(format!("Save RAM not written: {e}"));
        }
        self.rate_frames += ran;
        let elapsed = self.rate_at.elapsed().as_secs_f64();
        if elapsed >= 1.0 {
            self.rate = self.rate_frames as f64 / elapsed;
            self.rate_at = Instant::now();
            self.rate_frames = 0;
        }
    }

    /// The game is at its own speed, and sound is wanted.
    fn audible(&self) -> bool {
        self.cfg.sound && !self.fast && !self.rewinding && self.boost == 1
    }

    /// The sound of the last [`App::emulate`] call (interleaved left, right).
    fn samples(&self) -> &[i16] {
        &self.sample_buf
    }

    /// The game is on the screen: `Some(dimmed)`.
    fn shows_game(&self) -> Option<bool> {
        self.machine.as_ref()?;
        match self.screen {
            Screen::Running => Some(false),
            Screen::Paused | Screen::Slots { .. } | Screen::Help | Screen::Cheats | Screen::TypeCheat(_) => Some(true),
            Screen::Launcher | Screen::Browser(_) => None,
        }
    }

    fn draw(&mut self, fb: &mut Framebuffer) {
        let game = self.shows_game();
        fb.clear(color::BG);
        if let (Some(_), Some(m)) = (game, &self.machine) {
            draw::picture(fb, m.frame(), m.size().0, m.size().1);
        }
        if game == Some(true) {
            draw::shade(fb, 0, 0, W, H, color::BG, DIM);
        }
        match &mut self.screen {
            Screen::Launcher => self.draw_launcher(fb),
            Screen::Browser(b) => b.draw(fb, 2),
            Screen::Paused => self.pause.draw(fb, PAUSE.len(), 2, true),
            Screen::Slots { .. } => self.slots.draw(fb, SLOTS, 2, true),
            Screen::Cheats => self.cheat_menu.draw(fb, 14, 2, true),
            Screen::TypeCheat(text) => draw_typing(fb, text, self.machine.as_ref().is_some_and(Console::is_gba)),
            Screen::Help => draw_help(fb),
            Screen::Running => if self.cfg.status { self.draw_status(fb) },
        }
        if !self.message.is_empty() && self.message_at.elapsed() < MESSAGE_TIME {
            let msg = draw::ellipsize(&self.message, W - 24, 1);
            let w = draw::text_width(&msg, 1) + 16;
            let x = ((W - w) / 2) as i32;
            draw::panel(fb, x, 8, w, draw::line_height(1) + 8, true);
            draw::text(fb, x + 8, 13, &msg, color::WARN, 1);
        }
    }

    fn draw_launcher(&mut self, fb: &mut Framebuffer) {
        let centred = |fb: &mut Framebuffer, y: i32, text: &str, rgb, scale| {
            let x = (W as i32 - draw::text_width(text, scale) as i32) / 2;
            draw::text(fb, x, y, text, rgb, scale);
        };
        centred(fb, 34, "ezgb", color::ACCENT, 6);
        centred(fb, 88, "a Game Boy and Game Boy Advance emulator, written from scratch", color::DIM, 1);
        self.launcher.draw(fb, 10, 2, false);
        if self.cfg.recent.is_empty() {
            centred(fb, H as i32 - 36, "New here? Choose a .gb, .gbc, .gba or .zip game. Controls lists every key.", color::TEXT, 1);
        }
        centred(fb, H as i32 - 20, "Up/Down select   Enter choose   mouse works too", color::DIM, 1);
    }

    fn draw_status(&self, fb: &mut Framebuffer) {
        let Some(m) = &self.machine else { return };
        let line = draw::line_height(1);
        let y = (H - line - 2) as i32;
        draw::shade(fb, 0, y - 2, W, line + 4, color::BG, 200);
        let mode = if self.rewinding {
            format!("<< rewind, {:.0} s left", self.rewind.frames() as f64 / GB_FPS)
        } else if self.fast {
            ">> fast-forward".into()
        } else if self.boost > 1 {
            format!(">> speed x{}", self.boost)
        } else {
            format!("cap {}", cap_label(self.cfg.fps_cap))
        };
        let text = format!("{} frames   {:.1} fps   {mode}   Esc: menu", m.frames_run(), self.rate);
        draw::text(fb, 6, y, &text, color::TEXT, 1);
    }

    /// "Game - ezgb 1.0.0" while one is loaded.
    fn title(&self) -> String {
        let app = format!("ezgb {}", env!("CARGO_PKG_VERSION"));
        match self.rom_path.as_ref().and_then(|p| p.file_stem()) {
            Some(game) => format!("{} - {app}", game.to_string_lossy()),
            None => app,
        }
    }
}

/// The line being typed, and what to type.
fn draw_typing(fb: &mut Framebuffer, text: &str, gba: bool) {
    // Keep the end in sight: that is where the next letter goes.
    let from = text.len().saturating_sub(34);
    let lines = [
        format!("{}_", &text[from..]), String::new(),
        "Type a code, then a name if you like:".into(),
        if gba { "82001234:0063 Always 99 lives" } else { "01FF16D0 Infinite lives" }.into(), String::new(),
        "Enter: add    Esc: cancel".into(),
    ];
    let mut menu = Menu::new("Add a code", lines.to_vec());
    menu.highlight = false;
    menu.min_width = draw::text_width("Type a code, then a name if you like:", 2);
    menu.draw(fb, 6, 2, true);
}

fn draw_help(fb: &mut Framebuffer) {
    let lines: Vec<String> = pad::KEYS.iter().map(|&(_, label)| label)
        .chain([""])
        .chain(pad::HOTKEYS.iter().copied())
        .map(String::from)
        .collect();
    let rows = lines.len();
    let mut menu = Menu::new("Controls (any key closes)", lines);
    menu.highlight = false;
    menu.draw(fb, rows, 2, true);
}

/// Build the window image, `r` times the size of the UI surface `fb`
/// (512x448). Each surface pixel becomes an `r`x`r` block, except where it
/// still shows the game exactly as [`App::draw`] put it there (darkened when
/// `dim`): there the block comes from `hi`, the game picture filtered to the
/// window's size. Menus, text and the status bar keep their crisp pixels.
fn compose(fb: &[u32], game: Option<(&[u32], usize, bool)>, hi: Option<&[u32]>, r: usize, out: &mut Vec<u32>) {
    let ow = W * r;
    out.resize(ow * H * r, 0);
    // Every pixel enlarged as it is.
    for (line, block) in fb.as_chunks::<W>().0.iter().zip(out.chunks_exact_mut(ow * r)) {
        let (first, rest) = block.split_at_mut(ow);
        for (&p, cells) in line.iter().zip(first.chunks_exact_mut(r)) {
            cells.fill(p);
        }
        for row in rest.chunks_exact_mut(ow) {
            row.copy_from_slice(first);
        }
    }
    let (Some((frame, w, dim)), Some(hi)) = (game, hi) else { return };
    let mix = |p: u32| if dim { draw::mix(p, color::BG, DIM) } else { p };
    let h = frame.len() / w;
    let (scale, left, top) = draw::picture_at(W, H, w, h);
    let hw = w * scale * r;
    for y in 0..h * scale {
        let source = &frame[y / scale * w..][..w];
        let shown = &fb[(top + y) * W + left..][..w * scale];
        for dy in 0..r {
            let filtered = &hi[(y * r + dy) * hw..][..hw];
            let row = &mut out[((top + y) * r + dy) * ow + left * r..][..hw];
            for (x, (cells, new)) in row.chunks_exact_mut(r).zip(filtered.chunks_exact(r)).enumerate() {
                if shown[x] == mix(source[x / scale]) {
                    for (c, &p) in cells.iter_mut().zip(new) { *c = mix(p); }
                }
            }
        }
    }
}

/// The file of one kind kept for the game at `rom`, named after it: its whole
/// file name, so that a Game Boy and a Game Boy Advance game called the same
/// have their own.
fn file_for(home: &Path, dir: &str, rom: &Path, suffix: &str) -> PathBuf {
    let mut name = rom.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    home.join(dir).join(name)
}
/// Read a [`file_for`] file, or the one an older version kept for the game,
/// named without the ROM's extension. `None` when there is neither.
fn read_kept(file: &Path, rom: &Path) -> Result<Option<Vec<u8>>, String> {
    let old = file.with_file_name(rom.file_stem().unwrap_or_default());
    let mut old = old.into_os_string();
    old.push(".");
    old.push(file.extension().unwrap_or_default());
    for path in [file, Path::new(&old)] {
        match std::fs::read(path) {
            Ok(data) => return Ok(Some(data)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Ok(None)
}
fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    config::write_file(path, data).map_err(|e| format!("{}: {e}", path.display()))
}
fn ui_key(key: Key) -> Option<UiKey> { Some(match key {
    Key::Up => UiKey::Up, Key::Down => UiKey::Down, Key::PageUp => UiKey::PageUp,
    Key::PageDown => UiKey::PageDown, Key::Home => UiKey::Home, Key::End => UiKey::End,
    Key::Enter | Key::NumPadEnter => UiKey::Enter, Key::Backspace => UiKey::Back,
    Key::Escape => UiKey::Escape, _ => return None,
}) }

/// The letter on a key, for typing a cheat.
fn letter(key: Key, shift: bool) -> Option<char> {
    match key {
        Key::Space => return Some(' '),
        Key::Minus | Key::NumPadMinus => return Some('-'),
        Key::Equal | Key::NumPadPlus => return Some('+'),
        Key::Semicolon => return Some(':'),
        _ => {}
    }
    // Their names: "A", "Key0", "NumPad0".
    let name = format!("{key:?}");
    let name = name.trim_start_matches("NumPad").trim_start_matches("Key");
    let c = name.chars().next().filter(|c| name.len() == 1 && c.is_ascii_alphanumeric())?;
    Some(if shift { c } else { c.to_ascii_lowercase() })
}

/// The buttons held on the keyboard.
pub(crate) fn keyboard_pad(win: &Window) -> Pad {
    [
        (Key::Z, key::B), (Key::X, key::A), (Key::Q, key::L), (Key::W, key::R), (Key::Enter, key::START),
        (Key::RightShift, key::SELECT), (Key::Backspace, key::SELECT),
        (Key::Up, key::UP), (Key::Down, key::DOWN), (Key::Left, key::LEFT), (Key::Right, key::RIGHT),
    ].iter().filter(|(k, _)| win.is_key_down(*k)).fold(0, |pad, (_, bit)| pad | bit)
}

/// How many window pixels each surface pixel gets before minifb's own
/// scaling: 1 at window scale 1, else 2 (the game drawn at 4x, enough for
/// the filters).
fn render_factor(scale: u32) -> usize {
    scale.clamp(1, 2) as usize
}

fn open_window(scale: u32, title: &str) -> Result<Window, String> {
    let r = render_factor(scale);
    let scale = match scale as usize / r { 2 => Scale::X2, 4 => Scale::X4, _ => Scale::X1 };
    let options = WindowOptions { resize: true, scale, ..WindowOptions::default() };
    let mut win = Window::new(title, W * r, H * r, options).map_err(|e| format!("cannot open window: {e}"))?;
    win.set_target_fps(60);
    Ok(win)
}

/// The mouse, turned into menu input: moving selects, a click chooses.
#[derive(Default)]
struct Mouse { down: bool, last: Option<(i32, i32)> }

impl Mouse {
    fn poll(&mut self, win: &Window, r: usize) -> Option<Input> {
        let down = win.get_mouse_down(MouseButton::Left);
        let clicked = down && !self.down;
        self.down = down;
        let (x, y) = win.get_mouse_pos(MouseMode::Discard).map(|(x, y)| ((x / r as f32) as i32, (y / r as f32) as i32))?;
        // A pointer that just lies there must not fight the keyboard.
        let moved = self.last.is_some_and(|last| last != (x, y));
        self.last = Some((x, y));
        (moved || clicked).then_some(Input::Mouse { x, y, clicked })
    }
}

/// Show the surface, through the picture filter where it shows the game.
#[derive(Default)]
struct Presenter { scaler: Scaler, out: Vec<u32> }

impl Presenter {
    fn image<'a>(&'a mut self, app: &App, fb: &'a Framebuffer, r: usize) -> &'a [u32] {
        let game = app.shows_game().zip(app.machine.as_ref()).map(|(dim, m)| (m.frame(), m.size().0, dim));
        let filtered = game.filter(|_| app.cfg.filter != Filter::Nearest);
        if r == 1 && filtered.is_none() {
            return fb.as_u32_slice();
        }
        self.scaler.filter = app.cfg.filter;
        let hi = filtered.map(|(frame, w, _)| {
            let h = frame.len() / w;
            self.scaler.run(frame, w, h, draw::picture_at(W, H, w, h).0 * r)
        });
        compose(fb.as_u32_slice(), game, hi, r, &mut self.out);
        &self.out
    }
}

/// Run the launcher, optionally starting a ROM directly.
/// Settings come from `ui.conf` in [`config::dir`]; with no usable last
/// directory the browser starts in the current directory.
pub fn run(rom: Option<&Path>) -> Result<(), String> {
    let cfg = Config::load();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let directory = cfg.last_dir.clone().filter(|d| d.is_dir()).unwrap_or(cwd);
    let mut app = App::with_config(directory, cfg, config::dir());
    if !app.cfg.read_ok() {
        app.say("Settings file unreadable; changes will not be saved");
    }
    if let Some(path) = rom {
        // A bad --rom is an error, not a reason to start the launcher.
        app.load(path)?;
    }
    let result = window_loop(&mut app);
    // The directory last browsed is written here too, in case the window
    // closed while the browser was open.
    let _ = app.persist();
    app.leave_game()?;
    result
}

fn window_loop(app: &mut App) -> Result<(), String> {
    let (mut scale, mut title) = (app.cfg.scale, app.title());
    let mut win = open_window(scale, &title)?;
    let mut fb = Framebuffer::new(W, H);
    let mut presenter = Presenter::default();
    let mut pads = Gamepads::new();
    let mut held = PadButtons::default();
    let mut mouse = Mouse::default();
    let mut sound: Option<Sound> = None;
    let mut sound_wanted = false;
    let mut was_audible = false;
    while win.is_open() && !app.quit {
        if app.cfg.scale != scale {
            scale = app.cfg.scale;
            win = open_window(scale, &title)?;
            mouse = Mouse::default();
        }
        if app.title() != title {
            title = app.title();
            win.set_title(&title);
        }
        if app.cfg.sound != sound_wanted {
            sound_wanted = app.cfg.sound;
            sound = None;
            if sound_wanted {
                match Sound::open() {
                    Ok(s) => sound = Some(s),
                    Err(e) => app.say(format!("No sound: {e}")),
                }
            }
        }

        let before = std::mem::replace(&mut held, pads.poll());
        let pointer = mouse.poll(&win, render_factor(scale));
        let once = |key| win.is_key_pressed(key, KeyRepeat::No);
        if matches!(app.screen, Screen::Running) {
            for key in [Key::F5, Key::F9, Key::F12, Key::F2, Key::F, Key::Escape, Key::P] {
                if once(key) && matches!(app.screen, Screen::Running) { app.hotkey(key); }
            }
            if held.menu_combo(before) && matches!(app.screen, Screen::Running) { app.key(UiKey::Escape); }
        } else {
            // Escape does not repeat: held, it would open and close menus.
            let keys = win.get_keys_pressed(KeyRepeat::Yes).into_iter().filter(|&k| k != Key::Escape || once(k));
            let shift = win.is_key_down(Key::LeftShift) || win.is_key_down(Key::RightShift);
            for key in keys.filter(|&k| match letter(k, shift) {
                Some(c) => { app.typed(c); false }
                None => true,
            }).collect::<Vec<_>>().into_iter().filter_map(ui_key).chain(held.menu_keys(before)) {
                if !matches!(app.screen, Screen::Running) { app.key(key); }
            }
            if let Some(input) = pointer && !matches!(app.screen, Screen::Running) { app.input(input); }
        }

        let running = matches!(app.screen, Screen::Running);
        if running {
            // A Game Boy leaves the shoulder buttons free, for pads without
            // triggers.
            let gba = app.machine.as_ref().is_some_and(Console::is_gba);
            let (back, forth) = if gba { (0, 0) } else { (PadButtons::LB, PadButtons::RB) };
            let pad = keyboard_pad(&win) | held.game();
            let fast = win.is_key_down(Key::Tab) || held.has(PadButtons::RT | forth);
            let rewind = win.is_key_down(Key::R) || held.has(PadButtons::LT | back);
            app.emulate(pad, fast, rewind, Duration::from_millis(16));
        }
        if let Some(s) = &sound {
            let audible = running && app.audible();
            if audible { s.feed(app.samples()); } else if was_audible { s.stop(); }
            was_audible = audible;
            if let Some(e) = s.trouble() { app.say(e); }
        }
        app.draw(&mut fb);
        let r = render_factor(scale);
        win.update_with_buffer(presenter.image(app, &fb, r), W * r, H * r)
            .map_err(|e| format!("window update failed: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Choose a launcher or pause-menu item, wherever it is.
    fn launch(app: &mut App, item: Launch) {
        app.launcher.selected = app.launch.iter().position(|l| *l == item).unwrap();
        app.key(UiKey::Enter);
    }
    fn choose(app: &mut App, item: Pause) {
        assert!(matches!(app.screen, Screen::Paused));
        app.pause.selected = PAUSE.iter().position(|p| *p == item).unwrap();
        app.key(UiKey::Enter);
    }
    /// One frame, whatever the clock says.
    fn frame(app: &mut App) {
        app.sample_buf.clear();
        app.step(0);
    }

    #[test] fn launcher_browse_cancel_and_quit() {
        let mut app = App::new(std::env::temp_dir());
        app.key(UiKey::Enter); assert!(matches!(app.screen, Screen::Browser(_)));
        app.key(UiKey::Escape); assert!(matches!(app.screen, Screen::Launcher));
        launch(&mut app, Launch::Quit); assert!(app.quit);
    }
    #[test] fn failed_load_keeps_the_screen_and_machine() {
        let mut app = App::new(std::env::temp_dir());
        assert!(app.load(Path::new("/definitely-not-an-ezgb-rom")).is_err());
        assert!(matches!(app.screen, Screen::Launcher)); assert!(app.machine.is_none());
    }
    #[test] fn pause_resume_and_return_to_launcher() {
        let mut app = App::new(std::env::temp_dir()); app.screen = Screen::Running;
        app.key(UiKey::Escape); assert!(matches!(app.screen, Screen::Paused));
        app.key(UiKey::Escape); assert!(matches!(app.screen, Screen::Running));
        app.key(UiKey::Escape); choose(&mut app, Pause::Launcher);
        assert!(matches!(app.screen, Screen::Launcher));
    }
    fn fixture(name: &str, battery: bool) -> (PathBuf, PathBuf) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("ezgb-app-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let mut image = vec![0u8; 0x8000];
        if name.ends_with(".gba") {
            image[..4].copy_from_slice(&0xEAFF_FFFEu32.to_le_bytes()); // B .
            if battery { image[0x200..0x20B].copy_from_slice(b"SRAM_V113\0\0"); }
        } else {
            image[0x100..0x102].copy_from_slice(&[0x18, 0xFE]); // JR .
            // An MBC3 with a clock; every game here has 8 KiB of RAM.
            image[0x147] = if battery { 0x10 } else { 0x08 };
            image[0x149] = 2;
        }
        let path = dir.join(name);
        std::fs::write(&path, image).unwrap();
        (dir, path)
    }
    fn gb(app: &mut App) -> &mut crate::machine::Machine {
        match app.machine.as_mut().unwrap() {
            Console::Gb(m) => m,
            Console::Gba(_) => panic!("a Game Boy Advance game"),
        }
    }
    fn state(app: &App) -> Vec<u8> {
        app.machine.as_ref().unwrap().save()
    }

    #[test] fn battery_persists_reloads_and_rejects_wrong_size() {
        for name in ["game.gb", "game.gba"] {
            let (dir, path) = fixture(name, true);
            let mut app = App::new(dir.clone());
            app.load(&path).unwrap();
            let ram = |app: &mut App| match app.machine.as_mut().unwrap() {
                Console::Gb(m) => std::mem::replace(&mut m.cart.sram[7], 0xA5),
                Console::Gba(m) => std::mem::replace(&mut m.bus.cart.sram[7], 0xA5),
            };
            ram(&mut app);
            app.flush_battery().unwrap();
            let mut again = App::new(dir.clone());
            again.load(&path).unwrap();
            assert_eq!(ram(&mut again), 0xA5);
            // A truncated file must fail, and stay as it is.
            let file = dir.join("saves").join(format!("{name}.sav"));
            std::fs::write(&file, [1u8, 2, 3]).unwrap();
            let mut fresh = App::new(dir.clone());
            assert!(fresh.load(&path).unwrap_err().contains(".sav"));
            assert!(fresh.machine.is_none());
            assert_eq!(std::fs::read(&file).unwrap(), [1, 2, 3]);
            std::fs::remove_dir_all(dir).ok();
        }
    }

    #[test] fn a_save_from_an_older_version_is_found() {
        let (dir, path) = fixture("old.gb", true);
        std::fs::create_dir_all(dir.join("saves")).unwrap();
        std::fs::write(dir.join("saves/old.sav"), [7; 0x2000]).unwrap();
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        assert_eq!(gb(&mut app).cart.sram[0], 7);
        gb(&mut app).cart.sram[0] = 8;
        app.flush_battery().unwrap();
        assert_eq!(std::fs::read(dir.join("saves/old.gb.sav")).unwrap()[0], 8);
        assert_eq!(std::fs::read(dir.join("saves/old.sav")).unwrap()[0], 7);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn the_clock_of_a_cartridge_goes_on_while_the_game_is_off() {
        let (dir, path) = fixture("clock.gb", true);
        let file = dir.join("saves/clock.gb.sav");
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        app.leave_game().unwrap();
        assert!(!file.exists(), "it never ran");
        frame(&mut app);
        app.leave_game().unwrap();
        // As if that was an hour and a minute ago.
        let mut data = std::fs::read(&file).unwrap();
        let at = data.len() - 8;
        data[at..].copy_from_slice(&(unix_time() - 3660).to_le_bytes());
        std::fs::write(&file, data).unwrap();
        app.machine = None;
        app.load(&path).unwrap();
        app.leave_game().unwrap(); // not run, so not written
        frame(&mut app);
        app.leave_game().unwrap();
        let clock = std::fs::read(&file).unwrap()[0x2000..].to_vec();
        assert_eq!((clock[4], clock[8]), (1, 1), "minutes and hours");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn cheats_are_typed_used_and_kept_for_their_game() {
        let (dir, path) = fixture("game.gb", false);
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Cheats);
        app.key(UiKey::Enter); // the only item adds one
        assert!(matches!(app.screen, Screen::TypeCheat(_)));
        "0145".chars().for_each(|c| app.typed(c));
        app.key(UiKey::Enter);
        assert!(app.message.contains("Not a code") && matches!(&app.screen, Screen::TypeCheat(t) if t == "0145"));
        "23c1 all of it".chars().for_each(|c| app.typed(c));
        app.key(UiKey::Back);
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.items[0], "[x] all of i");
        assert_eq!(app.message, "");
        frame(&mut app);
        assert_eq!(gb(&mut app).wram[0x123], 0x45);
        app.draw(&mut Framebuffer::new(W, H));
        // The next start has it; another game does not.
        let mut again = App::new(dir.clone());
        again.load(&path).unwrap();
        frame(&mut again);
        assert_eq!(gb(&mut again).wram[0x123], 0x45);
        let other = dir.join("other.gb");
        std::fs::copy(&path, &other).unwrap();
        again.load(&other).unwrap();
        assert!(again.cheats.codes().is_empty());
        // Off, and then away.
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.items[0], "[ ] all of i");
        gb(&mut app).wram[0x123] = 1;
        frame(&mut app);
        assert_eq!(gb(&mut app).wram[0x123], 1);
        app.key(UiKey::Up);
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.title, "Remove which?");
        app.key(UiKey::Home);
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.items, ["Add a code..."]);
        app.key(UiKey::Escape);
        assert!(matches!(app.screen, Screen::Paused));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn keys_have_their_letters() {
        let keys = [Key::A, Key::Key0, Key::NumPad7, Key::Minus, Key::Space, Key::Equal, Key::Enter, Key::F5, Key::Up];
        let typed: Vec<_> = keys.into_iter().map(|k| letter(k, false)).collect();
        assert_eq!(typed, [Some('a'), Some('0'), Some('7'), Some('-'), Some(' '), Some('+'), None, None, None]);
        assert_eq!(letter(Key::A, true), Some('A'));
    }

    #[test] fn a_game_boy_advance_game_has_cheats_too() {
        let (dir, path) = fixture("cheat.gba", false);
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        app.cheats.add_line("32000005:0042 Lives").unwrap();
        app.cheats_changed();
        app.screen = Screen::TypeCheat("8200".into());
        app.draw(&mut Framebuffer::new(W, H));
        app.load(&path).unwrap();
        frame(&mut app);
        let Some(Console::Gba(m)) = &app.machine else { panic!() };
        assert_eq!(m.bus.ewram[5], 0x42);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn slots_screenshots_and_saves_never_collide() {
        let (dir, path) = fixture("a.b.gb", false);
        let path2 = dir.join("a.b.gbc");
        std::fs::copy(&path, &path2).unwrap();
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        gb(&mut app).cart.sram[0] = 9;
        let saved = state(&app);
        app.save_slot(1).unwrap();
        assert_eq!(std::fs::read(dir.join("states/a.b.gb-slot1.state")).unwrap(), saved);
        app.screenshot();
        app.screenshot();
        assert!(dir.join("screens/a.b.gb-0.png").exists() && dir.join("screens/a.b.gb-1.png").exists());
        // The same name but for the extension has its own slots.
        let one = app.slot_path(1);
        app.load(&path2).unwrap();
        assert_ne!(one, app.slot_path(1));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn corrupt_slot_leaves_machine_untouched() {
        let (dir, path) = fixture("slot.gb", false);
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        gb(&mut app).cart.sram[0] = 5;
        let before = state(&app);
        let slot = app.slot_path(1).unwrap();
        std::fs::create_dir_all(dir.join("states")).unwrap();
        std::fs::write(&slot, b"garbage").unwrap();
        assert!(app.load_slot(1).is_err());
        assert_eq!(state(&app), before);
        app.save_slot(1).unwrap();
        app.load_slot(1).unwrap();
        assert_eq!(state(&app), before);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn fast_forward_runs_ahead_and_rewind_goes_back() {
        let (dir, path) = fixture("rewind.gb", false);
        let mut app = App::new(dir.clone()); app.load(&path).unwrap();
        frame(&mut app);
        let early = state(&app);
        app.emulate(0, true, false, Duration::from_millis(30));
        assert!(app.samples().is_empty(), "silent");
        let ran = app.machine.as_ref().unwrap().frames_run();
        assert!(ran > 2, "{ran} frames");
        for n in (1..ran).rev() {
            app.emulate(0, true, true, Duration::ZERO);
            assert!(app.samples().is_empty());
            assert_eq!(app.machine.as_ref().unwrap().frames_run(), n, "rewind wins over fast-forward");
        }
        assert_eq!(state(&app), early);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test] fn frames_follow_the_clock_and_the_speed() {
        let (dir, path) = fixture("pace.gb", false);
        let mut app = App::new(dir.clone()); app.load(&path).unwrap();
        app.emulate(0, false, false, Duration::from_secs(1));
        assert_eq!(app.machine.as_ref().unwrap().frames_run(), 0, "nothing is due yet");
        std::thread::sleep(Duration::from_millis(60));
        app.emulate(0, false, false, Duration::from_secs(1));
        assert!(app.machine.as_ref().unwrap().frames_run() >= 3);
        assert!(!app.samples().is_empty());
        app.hotkey(Key::F);
        assert_eq!((app.boost, app.pacer.fps()), (2, Some(2.0 * crate::pace::GB_FPS)));
        std::thread::sleep(Duration::from_millis(30));
        app.emulate(0, false, false, Duration::from_secs(1));
        assert!(app.samples().is_empty(), "no sound at x2");
        app.load(&path).unwrap();
        assert_eq!(app.boost, 1, "a game starts at normal speed");
        std::fs::remove_dir_all(dir).ok();
    }
    #[test] fn hotkeys_save_load_and_change_the_filter() {
        let (dir, path) = fixture("keys.gb", false);
        let mut app = App::new(dir.clone()); app.load(&path).unwrap();
        app.hotkey(Key::F9);
        assert_eq!(app.message, "Slot 1 is empty");
        gb(&mut app).wram[5] = 77;
        app.hotkey(Key::F5);
        gb(&mut app).wram[5] = 0;
        app.hotkey(Key::F9);
        assert_eq!(gb(&mut app).wram[5], 77);
        app.hotkey(Key::F2);
        assert_eq!(app.cfg.filter, Filter::Scale2x);
        app.hotkey(Key::P);
        assert!(matches!(app.screen, Screen::Paused));
        std::fs::remove_dir_all(dir).ok();
    }
    #[test] fn settings_change_from_the_menu_and_are_kept() {
        let (dir, path) = fixture("settings.gb", false);
        let file = dir.join("ui.conf");
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        app.key(UiKey::Escape);
        for item in [Pause::Status, Pause::Sound, Pause::Cap, Pause::Size, Pause::Filter] { choose(&mut app, item); }
        let kept = Config::load_from(&file);
        assert_eq!((kept.status, kept.sound, kept.fps_cap, kept.scale), (false, false, 120, 4));
        assert_eq!(kept.filter, Filter::Scale2x);
        choose(&mut app, Pause::Speed);
        assert_eq!(app.pacer.fps(), Some(240.0), "the speed multiplies the cap");
        choose(&mut app, Pause::Controls);
        assert!(matches!(app.screen, Screen::Help));
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Paused));
        std::fs::remove_dir_all(dir).ok();
    }
    #[test] fn save_ram_is_written_while_playing_and_only_when_it_changed() {
        let (dir, path) = fixture("autosave.gb", true);
        let mut app = App::new(dir.clone()); app.load(&path).unwrap();
        let file = dir.join("saves/autosave.gb.sav");
        let long_ago = Instant::now().checked_sub(BATTERY_EVERY).unwrap();
        app.battery_at = long_ago;
        app.emulate(0, false, false, Duration::ZERO);
        assert!(!file.exists(), "nothing to save yet");
        gb(&mut app).cart.sram[3] = 0x42;
        app.emulate(0, false, false, Duration::ZERO);
        assert!(!file.exists(), "not on every tick");
        app.battery_at = long_ago;
        app.emulate(0, false, false, Duration::ZERO);
        assert_eq!(std::fs::read(&file).unwrap()[3], 0x42);
        std::fs::remove_dir_all(dir).ok();
    }
    #[test] fn the_mouse_chooses_menu_items() {
        let mut app = App::new(std::env::temp_dir());
        app.draw(&mut Framebuffer::new(W, H));
        let i = app.launch.iter().position(|l| *l == Launch::Controls).unwrap() as i32;
        let hit = (0..H as i32).find(|&y| app.launcher.item_at(W as i32 / 2, y) == Some(i as usize)).unwrap();
        app.input(Input::Mouse { x: W as i32 / 2, y: hit + 2, clicked: false });
        assert_eq!(app.launcher.selected, i as usize);
        app.input(Input::Mouse { x: W as i32 / 2, y: hit + 2, clicked: true });
        assert!(matches!(app.screen, Screen::Help));
        app.input(Input::Mouse { x: 1, y: 1, clicked: true });
        assert!(matches!(app.screen, Screen::Launcher));
    }
    #[test] fn load_state_on_the_launcher_opens_the_last_game() {
        let (dir, path) = fixture("resume.gb", false);
        let mut app = App::new(dir.clone()); app.load(&path).unwrap();
        gb(&mut app).wram[9] = 9;
        assert!(app.use_slot(true, 1));
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Launcher);
        launch(&mut app, Launch::LoadState);
        assert!(matches!(app.screen, Screen::Slots { save: false }));
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Running));
        assert_eq!(gb(&mut app).wram[9], 9);
        std::fs::remove_dir_all(dir).ok();
    }

    /// A surface showing `frame`, as `App::draw` makes it.
    fn surface(frame: &[u32], w: usize) -> Framebuffer {
        let mut fb = Framebuffer::new(W, H);
        fb.clear(color::BG);
        draw::picture(&mut fb, frame, w, frame.len() / w);
        fb
    }
    fn game(w: usize, h: usize) -> Vec<u32> {
        (0..w * h).map(|i| (i as u32).wrapping_mul(2654435) & 0xff_ffff).collect()
    }
    /// Width, height, and how large the surface shows them.
    const SIZES: [(usize, usize, usize); 2] = [(160, 144, 3), (240, 160, 2)];

    #[test] fn compose_takes_the_filtered_game_and_keeps_ui_pixels() {
        for (w, h, scale) in SIZES {
            let frame = game(w, h);
            let hi: Vec<u32> = (0..w * h * (scale * 2).pow(2)).map(|i| i as u32 | 0x0100_0000).collect();
            let mut fb = surface(&frame, w);
            fb.set_pixel(200, 121, 0xabcdef); // a UI pixel over the game
            let mut out = Vec::new();
            compose(fb.as_u32_slice(), Some((&frame, w, false)), Some(&hi), 2, &mut out);
            let (gw, gh) = (w * scale * 2, h * scale * 2);
            let (left, top) = ((W * 2 - gw) / 2, (H * 2 - gh) / 2);
            for (i, &p) in out.iter().enumerate() {
                let (x, y) = (i % (W * 2), i / (W * 2));
                let game = (left..left + gw).contains(&x) && (top..top + gh).contains(&y);
                let want = match game {
                    _ if (x / 2, y / 2) == (200, 121) => 0xabcdef,
                    true => hi[(y - top) * gw + x - left],
                    false => color::BG,
                };
                assert_eq!(p, want, "width {w}, ({x}, {y})");
            }
        }
    }
    #[test] fn compose_dims_the_filtered_game_behind_menus() {
        for (w, h, scale) in SIZES {
            let frame = game(w, h);
            let mut fb = surface(&frame, w);
            draw::shade(&mut fb, 0, 0, W, H, color::BG, DIM);
            let mut out = Vec::new();
            compose(fb.as_u32_slice(), Some((&frame, w, true)), Some(&vec![0xffffff; w * h * scale * scale]), 1, &mut out);
            let white = draw::mix(0xffffff, color::BG, DIM);
            assert_eq!(out.iter().filter(|&&p| p == white).count(), w * h * scale * scale);
        }
    }
    #[test] fn compose_without_a_filter_enlarges_everything() {
        let frame = game(160, 144);
        let fb = surface(&frame, 160);
        let mut out = Vec::new();
        compose(fb.as_u32_slice(), Some((&frame, 160, false)), None, 2, &mut out);
        for (i, &p) in out.iter().enumerate() {
            assert_eq!(p, fb.pixel(i % (W * 2) / 2, i / (W * 2) / 2));
        }
    }
    /// Writes what the screens look like, to look at by hand:
    /// `EZGB_PREVIEW_ROM=game.gb EZGB_PREVIEW_OUT=dir cargo test --features window preview -- --ignored`
    #[test] #[ignore = "writes pictures for a person to look at"] fn preview() {
        let rom = PathBuf::from(std::env::var("EZGB_PREVIEW_ROM").unwrap());
        let out = PathBuf::from(std::env::var("EZGB_PREVIEW_OUT").unwrap());
        let mut app = App::new(rom.parent().unwrap().to_path_buf());
        let mut fb = Framebuffer::new(W, H);
        let mut shot = |app: &mut App, name: &str| {
            app.draw(&mut fb);
            let mut ppm = format!("P6 {W} {H} 255\n").into_bytes();
            ppm.extend(fb.as_u32_slice().iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
            std::fs::write(out.join(format!("ui-{name}.ppm")), ppm).unwrap();
        };
        shot(&mut app, "first");
        launch(&mut app, Launch::Browse); shot(&mut app, "browser");
        app.load(&rom).unwrap();
        for _ in 0..60 { frame(&mut app); }
        shot(&mut app, "running");
        app.key(UiKey::Escape); shot(&mut app, "paused");
        choose(&mut app, Pause::Controls); shot(&mut app, "controls");
        app.key(UiKey::Escape); choose(&mut app, Pause::Launcher); shot(&mut app, "launcher");
    }
    /// Every screen draws, at every window size and with a filter.
    #[test] fn every_screen_draws() {
      for name in ["screens.gb", "screens.gba"] {
        let (dir, path) = fixture(name, false);
        let mut app = App::new(dir.clone());
        let mut presenter = Presenter::default();
        let mut fb = Framebuffer::new(W, H);
        let mut show = |app: &mut App| {
            for (r, filter) in [(1, Filter::Nearest), (1, Filter::Crt), (2, Filter::Nearest), (2, Filter::Xbr)] {
                app.cfg.filter = filter;
                app.draw(&mut fb);
                assert_eq!(presenter.image(app, &fb, r).len(), W * r * H * r);
            }
        };
        show(&mut app);
        launch(&mut app, Launch::Browse); show(&mut app);
        app.load(&path).unwrap(); show(&mut app);
        app.key(UiKey::Escape); show(&mut app);
        choose(&mut app, Pause::Controls); show(&mut app);
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Save); show(&mut app);
        std::fs::remove_dir_all(dir).ok();
      }
    }
    #[test] fn four_slots_save_load_independently() {
        let (dir, path) = fixture("slots.gb", false);
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        for slot in 1..=SLOTS {
            gb(&mut app).cart.sram[0] = slot as u8;
            app.save_slot(slot).unwrap();
        }
        for slot in 1..=SLOTS {
            gb(&mut app).cart.sram[0] = 0;
            app.load_slot(slot).unwrap();
            assert_eq!(gb(&mut app).cart.sram[0], slot as u8);
        }
        // The slot menu lists all four and labels empties.
        std::fs::remove_file(app.slot_path(2).unwrap()).unwrap();
        app.refresh_slots(false);
        assert!(matches!(app.screen, Screen::Slots { save: false }));
        assert_eq!(app.slots.items.len(), SLOTS);
        assert!(app.slots.items[1].contains("empty"));
        assert!(!app.slots.items[0].contains("empty"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn recent_games_show_on_the_launcher_and_boot_from_it() {
        let (dir, path) = fixture("recent.gb", false);
        let cfg_path = dir.join("ui.conf");
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        // The last game comes first.
        app.screen = Screen::Launcher;
        assert_eq!(app.launch[0], Launch::Recent(path.clone()));
        assert_eq!(app.launcher.items[0], "Play recent.gb");
        // Leave to the launcher and reboot from it.
        app.machine = None;
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Running));
        assert!(app.machine.is_some());
        // The settings file remembers the game and its directory.
        let saved = Config::load_from(&cfg_path);
        assert_eq!(saved.recent, vec![path.clone()]);
        assert_eq!(saved.last_dir.as_deref(), Some(dir.as_path()));
        // A second session starts in that directory and lists the game.
        let again = App::with_config(PathBuf::from("/"), saved, dir.clone());
        assert_eq!(again.launch[0], Launch::Recent(path.clone()));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn a_vanished_recent_game_is_dropped_from_the_list() {
        let (dir, path) = fixture("gone.gb", false);
        let cfg_path = dir.join("ui.conf");
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        app.machine = None;
        app.screen = Screen::Launcher;
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Launcher));
        assert!(!app.message.is_empty(), "the failure is shown");
        assert!(app.cfg.recent.is_empty(), "the gone game is forgotten");
        assert_eq!(app.launch[0], Launch::Browse);
        assert!(Config::load_from(&cfg_path).recent.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn an_unreadable_settings_file_is_never_overwritten() {
        let (dir, path) = fixture("cfg.gb", false);
        let cfg_path = dir.join("ui.conf");
        // A directory in place of the file: read fails with something other
        // than NotFound, so the config is marked unreadable.
        std::fs::create_dir_all(&cfg_path).unwrap();
        let cfg = Config::load_from(&cfg_path);
        assert!(!cfg.read_ok());
        let mut app = App::with_config(dir.clone(), cfg, dir.clone());
        app.load(&path).unwrap();
        assert!(app.message.contains("Settings not saved"), "{}", app.message);
        assert!(cfg_path.is_dir(), "the unreadable file is left alone");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn changing_the_timeline_forgets_the_rewind_history() {
        let (dir, path) = fixture("history.gb", false);
        let mut app = App::new(dir.clone()); app.load(&path).unwrap();
        frame(&mut app);
        assert_eq!(app.rewind.frames(), 1);
        app.save_slot(1).unwrap(); app.load_slot(1).unwrap();
        assert_eq!(app.rewind.frames(), 0);
        frame(&mut app);
        app.key(UiKey::Escape); choose(&mut app, Pause::Reset);
        assert_eq!(app.rewind.frames(), 0);
        frame(&mut app); app.load(&path).unwrap();
        assert_eq!(app.rewind.frames(), 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test] fn slot_menu_keeps_the_game_visible_behind_it() {
        // The save/load slot submenu is drawn over the paused game, not
        // over a black backdrop (it used to drop the frame).
        let (dir, path) = fixture("slots_bg.gb", false);
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        frame(&mut app);
        app.refresh_slots(true);
        assert!(matches!(app.screen, Screen::Slots { .. }));
        let mut fb = Framebuffer::new(W, H);
        app.draw(&mut fb);
        let pixel = app.machine.as_ref().unwrap().frame()[0];
        // The fixture's frame is a flat colour; its top left corner must show
        // it, not the UI backdrop.
        assert_ne!(pixel, color::BG);
        assert_eq!(fb.pixel((W - 480) / 2, (H - 432) / 2), draw::mix(pixel, color::BG, DIM));
        std::fs::remove_dir_all(dir).ok();
    }
}

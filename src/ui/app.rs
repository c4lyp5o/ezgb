//! The windowed front end: launcher, ROM browser, running view with a status
//! bar, and a pause menu (save/load state slots, screenshot, scale, sound,
//! frame cap, picture filter, controls). Everything is drawn by `ui::draw`
//! into one 512x448 surface with the game picture in it. At window scale 2
//! and up, that surface is presented at twice the size, with the game's
//! pixels replaced by the picture filter's output (see [`compose`]); minifb
//! scales the rest of the way.
//!
//! Emulation runs in wall-clock slices (~16 ms) between window updates. Pad
//! input is applied at slice boundaries.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Scale, Window, WindowOptions};

use super::audio::Sound;
use super::config::{self, Config};
use super::draw::{self, color};
use super::gamepad::Gamepads;
use super::pad::{self, PadButtons};
use super::widgets::{Browser, Event, Menu, Pick, UiKey};
use crate::cartridge::Cartridge;
use crate::cheat::Choice;
use crate::fb::Framebuffer;
use crate::frame::{HEIGHT as GB_H, WIDTH as GB_W};
use crate::gba::{self, Gba, GbaCart, SCREEN_H as GBA_H, SCREEN_W as GBA_W};
use crate::machine::{Machine, button};
use crate::pace::{next_speed, speed_label, Pacer, GB_FPS};
use crate::video::{Filter, Scaler};

const W: usize = 512;
const H: usize = 448;
const SLOTS: usize = 4;

/// The running game: a Game Boy machine or a Game Boy Advance one. Both are
/// boxed: the Game Boy machine (WRAM, PPU tables, APU) is a few dozen KB, and
/// the GBA one has its bus buffers of the same order.
enum Running {
    Gb(Box<Machine>),
    Gba(Box<Gba>),
}

impl Running {
    fn is_gba(&self) -> bool {
        matches!(self, Running::Gba(_))
    }

    fn frames_run(&self) -> u64 {
        match self {
            Running::Gb(m) => m.frames_run,
            Running::Gba(g) => g.frames_run,
        }
    }

    /// The picture as the UI shows it (width x height packed pixels).
    fn picture(&self) -> Framebuffer {
        let (pixels, w, h) = match self {
            Running::Gb(m) => (m.frame(), GB_W, GB_H),
            Running::Gba(g) => (g.frame(), GBA_W, GBA_H),
        };
        let mut f = Framebuffer::new(w, h);
        for (dst, &p) in f.pixels_mut().iter_mut().zip(pixels) {
            *dst = p;
        }
        f
    }

    fn set_pad(&mut self, gb: u8, gba: u16) {
        match self {
            Running::Gb(m) => m.set_buttons(gb),
            Running::Gba(g) => g.set_buttons(gba),
        }
    }

    fn reset(&mut self) {
        match self {
            Running::Gb(m) => m.reset(),
            Running::Gba(g) => g.reset(),
        }
    }

    fn save(&self) -> Vec<u8> {
        match self {
            Running::Gb(m) => m.save(),
            Running::Gba(g) => g.save(),
        }
    }

    fn load(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Running::Gb(m) => m.load(data),
            Running::Gba(g) => g.load(data),
        }
    }

    fn drain_samples(&mut self) -> Vec<i16> {
        match self {
            Running::Gb(m) => m.drain_samples(),
            // The GBA has no sound yet.
            Running::Gba(_) => Vec::new(),
        }
    }

    fn set_cheats(&mut self, codes: &[crate::cheat::Code]) {
        if let Running::Gb(m) = self {
            m.set_cheats(codes);
        }
    }

    /// The battery-backed save RAM and whether the cartridge has a battery.
    fn save_ram(&self) -> (&[u8], bool) {
        match self {
            Running::Gb(m) => (&m.cart.sram, m.cart.battery),
            Running::Gba(g) => (&g.bus.cart.sram, true),
        }
    }

}

/// What the game picture looks like in `App::fb` this frame, for [`compose`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    /// Not shown (launcher, browser).
    None,
    /// Doubled, as drawn by `blit`.
    Game,
    /// Doubled and darkened behind a menu.
    Dimmed,
}

/// How far menus darken the game behind them.
const DIM: u32 = 110;

enum Screen {
    Launcher,
    Browse(Box<Browser>),
    Running,
    Paused,
    Slots { save: bool },
    Help,
    Cheats,
    TypeCheat(String),
}

struct App {
    cfg: Config,
    win: Window,
    fb: Framebuffer,
    /// Last emulated frame, shown under menus.
    frame: Framebuffer,
    screen: Screen,
    game: Option<Running>,
    sound: Option<Sound>,
    launcher: Menu,
    /// The launcher items' actions.
    launch: Vec<Launch>,
    pause: Menu,
    slots: Menu,
    /// The cheat list menu.
    cheat_menu: Menu,
    toast: Option<(String, Instant)>,
    /// When the pause menu opened: a held Escape must not bounce straight out.
    paused_at: Instant,
    mouse_was_down: bool,
    mouse_last: Option<(i32, i32)>,
    mouse_moves: u32,
    // Speed accounting for the status bar.
    rate_at: Instant,
    rate_frames: u64,
    speed: f64,
    /// Holds emulation to `cfg.fps_cap`.
    pacer: Pacer,
    /// Rewind snapshots of the running game, and whether R was held on
    /// the last tick.
    rewind: crate::rewind::Rewind,
    rewinding: bool,
    /// Tab was held on the last tick (fast-forward).
    fast: bool,
    /// Speed multiplier chosen with F or the pause menu: 1, 2, 4 or 8.
    boost: u32,
    layer: Layer,
    /// Bumped whenever `frame` changes, so the filter only reruns on a new
    /// picture.
    frame_gen: u64,
    scaler: Scaler,
    /// (frame_gen, filter, factor) the scaler's output was made for.
    scaled: Option<(u64, Filter, usize)>,
    /// The window image when it is bigger than `fb`.
    out: Vec<u32>,
    pads: Gamepads,
    /// Gamepad buttons this tick and the one before.
    pad: PadButtons,
    pad_before: PadButtons,
    /// The running game's battery file and the RAM last written to it.
    battery: Option<(PathBuf, Vec<u8>)>,
    /// This game's cheat codes, saved in `<rom>.ezgb-cheats`.
    cheats: crate::cheat::Cheats,
    battery_checked: Instant,
    quit: bool,
}

/// How many window pixels each 512x448 surface pixel gets before minifb's
/// own scaling: 1 at window scale 1, else 2.
fn render_factor(scale: u32) -> usize {
    scale.clamp(1, 2) as usize
}

fn open_window(scale: u32) -> Result<Window, String> {
    let r = render_factor(scale);
    let s = match scale / r as u32 {
        2 => Scale::X2,
        4 => Scale::X4,
        _ => Scale::X1,
    };
    let mut win = Window::new(
        &format!("ezgb {}", env!("CARGO_PKG_VERSION")),
        W * r,
        H * r,
        WindowOptions {
            scale: s,
            resize: true,
            ..WindowOptions::default()
        },
    )
    .map_err(|e| format!("cannot open window: {e}"))?;
    win.set_target_fps(60);
    Ok(win)
}

fn ui_key(k: Key) -> Option<UiKey> {
    Some(match k {
        Key::Up => UiKey::Up,
        Key::Down => UiKey::Down,
        Key::PageUp => UiKey::PageUp,
        Key::PageDown => UiKey::PageDown,
        Key::Home => UiKey::Home,
        Key::End => UiKey::End,
        Key::Enter | Key::NumPadEnter => UiKey::Enter,
        Key::Backspace => UiKey::Back,
        Key::Escape => UiKey::Escape,
        _ => return None,
    })
}

/// The letter on a key, for typing a cheat code.
fn letter(key: Key, shift: bool) -> Option<char> {
    match key {
        Key::Space => return Some(' '),
        Key::Minus | Key::NumPadMinus => return Some('-'),
        Key::Equal | Key::NumPadPlus => return Some('+'),
        _ => {}
    }
    let name = format!("{key:?}");
    let name = name.trim_start_matches("NumPad").trim_start_matches("Key");
    let c = name.chars().next().filter(|c| name.len() == 1 && c.is_ascii_alphanumeric())?;
    Some(if shift { c } else { c.to_ascii_lowercase() })
}

/// The Game Boy pad from the keyboard.
fn pad_from_keys(win: &Window) -> u8 {
    let map = [
        (Key::X, button::A),
        (Key::Z, button::B),
        (Key::Backspace, button::SELECT),
        (Key::Enter, button::START),
        (Key::Up, button::UP),
        (Key::Down, button::DOWN),
        (Key::Left, button::LEFT),
        (Key::Right, button::RIGHT),
    ];
    map.iter()
        .filter(|(k, _)| win.is_key_down(*k))
        .fold(0u8, |b, (_, bit)| b | bit)
}

fn size_label(scale: u32) -> String {
    format!("Window size: {}x{}", W * scale as usize, H * scale as usize)
}

/// The Game Boy Advance pad from the keyboard and gamepad: the same keys as
/// the Game Boy's, plus Q/W for L/R.
fn gba_pad(win: &Window, pad: PadButtons) -> u16 {
    let mut bits = gba_pad_keys(pad);
    let map = [
        (Key::X, gba::key::A),
        (Key::Z, gba::key::B),
        (Key::Backspace, gba::key::SELECT),
        (Key::RightShift, gba::key::SELECT),
        (Key::Enter, gba::key::START),
        (Key::Up, gba::key::UP),
        (Key::Down, gba::key::DOWN),
        (Key::Left, gba::key::LEFT),
        (Key::Right, gba::key::RIGHT),
        (Key::Q, gba::key::L),
        (Key::W, gba::key::R),
    ];
    for (k, bit) in map {
        if win.is_key_down(k) {
            bits |= bit;
        }
    }
    bits
}

/// The gamepad half of [`gba_pad`].
fn gba_pad_keys(pad: PadButtons) -> u16 {
    let mut bits = 0u16;
    let map = [
        (PadButtons::UP, gba::key::UP),
        (PadButtons::DOWN, gba::key::DOWN),
        (PadButtons::LEFT, gba::key::LEFT),
        (PadButtons::RIGHT, gba::key::RIGHT),
        (PadButtons::SOUTH | PadButtons::WEST, gba::key::B),
        (PadButtons::EAST | PadButtons::NORTH, gba::key::A),
        (PadButtons::BACK, gba::key::SELECT),
        (PadButtons::START, gba::key::START),
        (PadButtons::LB, gba::key::L),
        (PadButtons::RB, gba::key::R),
    ];
    for (p, bit) in map {
        if pad.has(p) {
            bits |= bit;
        }
    }
    bits
}

fn cap_label(cap: u32) -> String {
    match cap {
        0 => "off".into(),
        60 => "60 (real time)".into(),
        n => format!("{n} ({:.1}x)", n as f64 / GB_FPS),
    }
}

/// What each launcher item does, in menu order.
#[derive(Clone, Debug)]
enum Launch {
    Boot,
    Browse,
    Recent(PathBuf),
    LoadState,
    Scale,
    Picture,
    Controls,
    Quit,
}

fn name_of(p: &Option<PathBuf>) -> String {
    p.as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "(not set)".into())
}

impl App {
    fn new(cfg: Config) -> Result<Self, String> {
        let win = open_window(cfg.scale)?;
        let mut app = Self {
            win,
            fb: Framebuffer::new(W, H),
            frame: Framebuffer::new(GB_W, GB_H),
            screen: Screen::Launcher,
            game: None,
            sound: None,
            launcher: Menu::new("ezgb", Vec::new()),
            launch: Vec::new(),
            pause: Menu::new("Paused", Vec::new()),
            slots: Menu::new("", Vec::new()),
            cheat_menu: Menu::new("Cheats", Vec::new()),
            toast: None,
            paused_at: Instant::now(),
            mouse_was_down: false,
            mouse_last: None,
            mouse_moves: 0,
            rate_at: Instant::now(),
            rate_frames: 0,
            speed: 0.0,
            pacer: Pacer::new(cfg.fps()),
            fast: false,
            boost: 1,
            layer: Layer::None,
            frame_gen: 0,
            scaler: Scaler::new(cfg.filter),
            scaled: None,
            out: Vec::new(),
            pads: Gamepads::new(),
            rewind: crate::rewind::Rewind::new(),
            rewinding: false,
            pad: PadButtons::default(),
            pad_before: PadButtons::default(),
            battery: None,
            cheats: crate::cheat::Cheats::default(),
            battery_checked: Instant::now(),
            quit: false,
            cfg,
        };
        app.pause.min_width = draw::text_width("FPS cap: 60 (real time)", 2);
        app.open_sound();
        app.refresh_launcher();
        Ok(app)
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn open_sound(&mut self) {
        self.sound = None;
        if self.cfg.sound {
            match Sound::open() {
                Ok(s) => self.sound = Some(s),
                Err(e) => self.toast(format!("No sound: {e}")),
            }
        }
    }

    fn refresh_launcher(&mut self) {
        let mut items: Vec<(String, Launch)> = vec![
            match &self.cfg.rom {
                Some(_) => (format!("Play {}", name_of(&self.cfg.rom)), Launch::Boot),
                None => ("Choose a game...".into(), Launch::Browse),
            },
            ("Browse for a game...".into(), Launch::Browse),
        ];
        if self.cfg.rom.is_none() {
            items.pop();
        }
        for r in self.cfg.recent.iter().filter(|r| Some(*r) != self.cfg.rom.as_ref()).take(4) {
            items.push((format!("  {}", name_of(&Some(r.clone()))), Launch::Recent(r.clone())));
        }
        items.extend([
            ("Load state...".into(), Launch::LoadState),
            (size_label(self.cfg.scale), Launch::Scale),
            (format!("Filter: {}", self.cfg.filter.label()), Launch::Picture),
            ("Controls".into(), Launch::Controls),
            ("Quit".into(), Launch::Quit),
        ]);
        let (labels, actions) = items.into_iter().unzip();
        self.launcher.set_items(labels);
        self.launch = actions;
    }

    fn refresh_pause(&mut self) {
        let status = if self.cfg.status {
            "Hide status bar"
        } else {
            "Show status bar"
        };
        let sound = if self.cfg.sound { "on" } else { "off" };
        let cap = cap_label(self.cfg.fps_cap);
        self.pause.set_items(vec![
            "Resume".into(),
            "Save state...".into(),
            "Load state...".into(),
            "Screenshot".into(),
            "Reset".into(),
            status.into(),
            format!("Sound: {sound}"),
            format!("Speed: {}", speed_label(self.boost)),
            format!("FPS cap: {cap}"),
            size_label(self.cfg.scale),
            format!("Filter: {}", self.cfg.filter.label()),
            "Cheats...".into(),
            "Controls".into(),
            "Back to launcher".into(),
            "Quit".into(),
        ]);
    }

    fn state_path(&self, slot: usize) -> PathBuf {
        let stem = self
            .cfg
            .rom
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "norom".into());
        config::dir()
            .join("states")
            .join(format!("{stem}-slot{slot}.state"))
    }

    fn refresh_slots(&mut self, save: bool) {
        self.slots.title = if save { "Save state" } else { "Load state" }.into();
        let items = (1..=SLOTS)
            .map(|s| {
                let p = self.state_path(s);
                match std::fs::metadata(&p).and_then(|m| m.modified()) {
                    Ok(t) => {
                        let age = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
                        format!("Slot {s}   saved {} ago", human_age(age))
                    }
                    Err(_) => format!("Slot {s}   (empty)"),
                }
            })
            .collect();
        self.slots.set_items(items);
        self.screen = Screen::Slots { save };
    }

    /// Where the game's battery-backed RAM is kept.
    fn battery_path(&self) -> PathBuf {
        let stem = self
            .cfg
            .rom
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "norom".into());
        config::dir().join("saves").join(format!("{stem}.sav"))
    }

    /// Build the running game for the chosen ROM: a Game Boy machine or a
    /// Game Boy Advance one, whichever the file is.
    fn new_machine(&mut self) -> Result<Running, String> {
        let rom = self.cfg.rom.as_ref().ok_or("choose a ROM first")?.clone();
        let bytes = crate::romzip::read(&rom).map_err(|e| format!("ROM: {e}"))?;
        let gba = crate::romzip::is_gba(&rom, &bytes);
        let cheats_path = self.cheat_path();
        if let Some(path) = cheats_path {
            self.cheats = match std::fs::read_to_string(&path) {
                Ok(text) => crate::cheat::Cheats::from_text(&text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    crate::cheat::Cheats::default()
                }
                Err(e) => {
                    self.toast(format!("Cheats not read: {e}"));
                    crate::cheat::Cheats::default()
                }
            };
        } else {
            self.cheats = crate::cheat::Cheats::default();
        }
        let saved = std::fs::read(self.battery_path()).ok();
        if gba {
            let mut cart = GbaCart::from_image(&bytes);
            if !self.cheats.codes().is_empty() {
                self.toast("Cheat codes are Game Boy only so far");
            }
            if let Some(data) = saved
                && data.len() == cart.sram.len()
            {
                cart.sram.copy_from_slice(&data);
            }
            let g = Gba::new(cart);
            return Ok(Running::Gba(Box::new(g)));
        }
        let mut cart = Cartridge::from_image(&bytes).map_err(|e| format!("ROM: {e}"))?;
        if let Some(data) = saved {
            if data.len() == cart.sram.len() {
                cart.sram.copy_from_slice(&data);
            } else {
                self.toast("Save RAM size does not match this cartridge");
            }
        }
        let mut m = Machine::new(cart);
        m.apu.capture = self.sound.is_some();
        m.set_cheats(&self.cheats.codes());
        Ok(Running::Gb(Box::new(m)))
    }

    /// Make `g` the running game, writing out the previous one's save RAM.
    fn set_machine(&mut self, g: Option<Running>) {
        self.flush_battery();
        self.battery = g.as_ref().and_then(|g| {
            let (sram, battery) = g.save_ram();
            battery.then(|| (self.battery_path(), sram.to_vec()))
        });
        self.rewind = if g.as_ref().is_some_and(Running::is_gba) {
            crate::rewind::Rewind::gba()
        } else {
            crate::rewind::Rewind::new()
        };
        if let Some(g) = &g {
            self.frame = g.picture();
            self.frame_gen += 1;
        }
        self.game = g;
        self.update_title();
        // Every game starts at normal speed.
        self.set_boost(1);
    }

    /// Run at `boost` times the frame-rate cap (no cap stays no cap).
    fn set_boost(&mut self, boost: u32) {
        self.boost = boost;
        self.pacer.set_fps(self.cfg.fps() * boost as f64);
    }

    /// "ezgb 1.0.0", plus the game's name while one is loaded.
    fn update_title(&mut self) {
        let mut title = format!("ezgb {}", env!("CARGO_PKG_VERSION"));
        if self.game.is_some()
            && let Some(stem) = self.cfg.rom.as_ref().and_then(|p| p.file_stem())
        {
            title = format!("{} - {title}", stem.to_string_lossy());
        }
        self.win.set_title(&title);
    }

    /// Write the game's battery-backed RAM if it changed since last time.
    fn flush_battery(&mut self) {
        self.battery_checked = Instant::now();
        let (Some(g), Some((path, saved))) = (&self.game, &mut self.battery) else {
            return;
        };
        let (sram, _) = g.save_ram();
        if sram == saved.as_slice() {
            return;
        }
        match config::write_file(path, sram) {
            Ok(()) => saved.clone_from(&sram.to_vec()),
            Err(e) => {
                let msg = format!("Save RAM not written: {e}");
                // Do not retry every tick; the next change tries again.
                saved.clone_from(&sram.to_vec());
                self.toast(msg);
            }
        }
    }

    fn boot(&mut self) {
        match self.new_machine() {
            Ok(g) => {
                let gba = g.is_gba();
                self.set_machine(Some(g));
                self.screen = Screen::Running;
                self.rate_at = Instant::now();
                self.rate_frames = 0;
                if let Some(rom) = self.cfg.rom.clone() {
                    self.cfg.remember(&rom);
                    let _ = self.cfg.save();
                    self.refresh_launcher();
                }
                if gba {
                    self.toast("GBA: arrows move, X/Z are A/B, Q/W are L/R. F speeds up, Esc opens the menu.");
                } else {
                    self.toast("Arrows move, X/Z are A/B, Enter is Start. F speeds up, Esc opens the menu.");
                }
            }
            Err(e) => self.toast(e),
        }
    }

    fn save_slot(&mut self, slot: usize) {
        let path = self.state_path(slot);
        let Some(g) = self.game.as_ref() else {
            return;
        };
        let bytes = g.save();
        match config::write_file(&path, &bytes) {
            Ok(()) => self.toast(format!("Saved slot {slot}")),
            Err(e) => self.toast(format!("Save failed: {e}")),
        }
    }

    fn load_slot(&mut self, slot: usize) {
        let path = self.state_path(slot);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => return self.toast(format!("Slot {slot} is empty")),
        };
        match self.new_machine().and_then(|mut g| {
            g.load(&bytes).map_err(|e| format!("load: {e}"))?;
            Ok(g)
        }) {
            Ok(g) => {
                self.frame = g.picture();
                self.frame_gen += 1;
                self.set_machine(Some(g));
                self.screen = Screen::Running;
                self.toast(format!("Loaded slot {slot}"));
            }
            Err(e) => self.toast(e),
        }
    }

    fn screenshot(&mut self) {
        let n = self.game.as_ref().map_or(0, Running::frames_run);
        let path = config::dir().join("screens").join(format!("ezgb-{n}.png"));
        let r = (|| -> Result<(), String> {
            std::fs::create_dir_all(path.parent().unwrap())
                .map_err(|e| format!("screens: {e}"))?;
            let (w, h, rgb8) = match &self.game {
                Some(g) => {
                    let f = g.picture();
                    let rgb8: Vec<u8> = f
                        .as_u32_slice()
                        .iter()
                        .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8])
                        .collect();
                    (f.width(), f.height(), rgb8)
                }
                None => (GB_W, GB_H, Vec::new()),
            };
            let file = std::fs::File::create(&path).map_err(|e| format!("{e}"))?;
            let mut enc = png::Encoder::new(file, w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().map_err(|e| format!("{e}"))?;
            wr.write_image_data(&rgb8).map_err(|e| format!("{e}"))?;
            Ok(())
        })();
        match r {
            Ok(()) => self.toast(format!("Screenshot: {}", path.display())),
            Err(e) => self.toast(format!("Screenshot failed: {e}")),
        }
    }

    fn set_scale(&mut self, scale: u32) {
        self.cfg.scale = scale;
        match open_window(scale) {
            Ok(w) => {
                self.win = w;
                self.update_title();
            }
            Err(e) => self.toast(e),
        }
        let _ = self.cfg.save();
    }

    /// 1, 2, 4, then back to 1.
    fn next_scale(&self) -> u32 {
        match self.cfg.scale {
            1 => 2,
            2 => 4,
            _ => 1,
        }
    }

    /// Run emulation for about `budget` wall time, keeping the newest frame.
    fn emulate(&mut self, budget: Duration) {
        if self.game.is_none() {
            self.screen = Screen::Launcher;
            return;
        }
        let started = Instant::now();
        let (gb, gba) = (pad_from_keys(&self.win) | self.pad.gb(), gba_pad(&self.win, self.pad));
        let g = self.game.as_mut().unwrap();
        g.set_pad(gb, gba);
        // Run whole frames so the picture and the audio stay coherent: as
        // many as the cap says are due (at least one when uncapped), within
        // the time budget of this window tick.
        // Tab held: run flat out for the slice. R held: step back one
        // snapshot per tick. On release the cap starts afresh rather than
        // owing (or being owed) the skipped time. On a Game Boy Advance the
        // pad's shoulder buttons are the console's L and R, so only the
        // keyboard drives rewind and fast-forward there.
        let gba = g.is_gba();
        let pad_rewind = !gba && self.pad.has(PadButtons::LB);
        let pad_fast = !gba && self.pad.has(PadButtons::RB);
        let rewinding = self.win.is_key_down(Key::R) || pad_rewind;
        let fast = !rewinding && (self.win.is_key_down(Key::Tab) || pad_fast);
        if (self.fast && !fast) || (self.rewinding && !rewinding) {
            self.pacer.reset();
        }
        self.fast = fast;
        self.rewinding = rewinding;
        let before = g.frames_run();
        if rewinding {
            match g {
                Running::Gb(m) => {
                    self.rewind.step_back(m);
                }
                Running::Gba(ga) => {
                    // The GBA load takes a frame to settle the PPU, so pop the
                    // snapshot and step it here.
                    if let Some(snap) = self.rewind.pop() {
                        if ga.load(&snap).is_ok() {
                            ga.run_frame();
                        } else {
                            self.rewind.give_up();
                        }
                    }
                }
            }
        } else {
            let due = if fast { u64::MAX } else { self.pacer.due() };
            let mut ran = 0;
            while ran < due && (ran == 0 || started.elapsed() < budget) {
                match g {
                    Running::Gb(m) => {
                        m.run_frame();
                        self.rewind.record_with(m.frames_run, || m.snapshot());
                    }
                    Running::Gba(ga) => {
                        ga.run_frame();
                        self.rewind.record_with(ga.frames_run, || ga.save());
                    }
                }
                ran += 1;
            }
            if !fast {
                self.pacer.ran(ran);
            }
        }
        // Only the last frame of the slice is shown.
        self.frame = self.game.as_ref().unwrap().picture();
        self.frame_gen += 1;
        if let Some(sound) = &self.sound {
            // Fast-forwarded sound would only pile up behind the picture.
            let samples = self.game.as_mut().unwrap().drain_samples();
            if !samples.is_empty() && !fast && !rewinding && self.boost == 1 {
                sound.feed_mono(&samples);
            }
        }
        let frames = self.game.as_ref().unwrap().frames_run().saturating_sub(before);
        if self.battery_checked.elapsed() >= Duration::from_secs(2) {
            self.flush_battery();
        }
        self.rate_frames += frames;
        let dt = self.rate_at.elapsed().as_secs_f64();
        if dt >= 1.0 {
            self.speed = self.rate_frames as f64 / dt;
            self.rate_at = Instant::now();
            self.rate_frames = 0;
        }
    }

    fn draw_status(&mut self) {
        let Some(g) = &self.game else { return };
        let frames_run = g.frames_run();
        let scale = 1;
        let lh = draw::line_height(scale);
        let y = (H - lh - 2) as i32;
        draw::shade(&mut self.fb, 0, y - 2, W, lh + 4, color::BG, 200);
        let cap = if self.rewinding {
            format!("<< rewind, {:.0} s left", self.rewind.seconds())
        } else if self.fast {
            ">> fast-forward".into()
        } else if self.boost > 1 {
            format!(">> speed x{}", self.boost)
        } else {
            match self.cfg.fps_cap {
                0 => "no cap".into(),
                n => format!("cap {n}"),
            }
        };
        let s = format!("{} frames   {:.1} fps   {cap}   Esc: menu", frames_run, self.speed);
        draw::text(&mut self.fb, 6, y, &s, color::TEXT, scale);
    }

    fn draw_toast(&mut self) {
        if let Some((msg, at)) = &self.toast {
            if at.elapsed() > Duration::from_secs(4) {
                self.toast = None;
                return;
            }
            let scale = 1;
            let msg = draw::ellipsize(msg, W - 24, scale);
            let w = draw::text_width(&msg, scale) + 16;
            let x = ((W - w) / 2) as i32;
            draw::panel(&mut self.fb, x, 8, w, draw::line_height(scale) + 8, true);
            draw::text(&mut self.fb, x + 8, 13, &msg, color::WARN, scale);
        }
    }

    fn draw_launcher(&mut self) {
        draw::fill(&mut self.fb, 0, 0, W, H, color::BG);
        let title = "ezgb";
        let tw = draw::text_width(title, 6) as i32;
        draw::text(&mut self.fb, (W as i32 - tw) / 2, 34, title, color::ACCENT, 6);
        let sub = "a Game Boy emulator, written from scratch";
        let sw = draw::text_width(sub, 1) as i32;
        draw::text(&mut self.fb, (W as i32 - sw) / 2, 92, sub, color::DIM, 1);
        self.launcher.title = "Start".into();
        self.launcher.draw(&mut self.fb, 10, 2, false);
        let foot = "Up/Down select   Enter choose   mouse works too";
        let fw = draw::text_width(foot, 1) as i32;
        draw::text(&mut self.fb, (W as i32 - fw) / 2, H as i32 - 20, foot, color::DIM, 1);
        if self.cfg.rom.is_none() {
            // First run: say what to do, above the footer.
            let hint = "New here? Choose a game: any .gb, .gbc, .gba or .zip ROM file. Controls lists every key.";
            let hw = draw::text_width(hint, 1) as i32;
            draw::text(&mut self.fb, (W as i32 - hw) / 2, H as i32 - 36, hint, color::TEXT, 1);
        }
    }

    fn draw_help(&mut self) {
        if self.game.is_some() {
            self.draw_game(true);
        } else {
            draw::fill(&mut self.fb, 0, 0, W, H, color::BG);
        }
        let lines: Vec<String> = pad::KEYS
            .iter()
            .map(|(_, label)| label.to_string())
            .chain([String::new()])
            .chain(pad::HOTKEYS.iter().map(|s| s.to_string()))
            .collect();
        let rows = lines.len();
        let mut m = Menu::new("Controls (any key closes)", lines);
        m.highlight = false;
        m.draw(&mut self.fb, rows, 2, true);
    }

    fn mouse(&mut self) -> Option<(i32, i32, bool)> {
        let down = self.win.get_mouse_down(MouseButton::Left);
        let clicked = down && !self.mouse_was_down;
        self.mouse_was_down = down;
        let r = render_factor(self.cfg.scale) as f32;
        let pos = self
            .win
            .get_mouse_pos(MouseMode::Discard)
            .map(|(x, y)| ((x / r) as i32, (y / r) as i32))?;
        if self.mouse_last.is_some_and(|l| l != pos) {
            self.mouse_moves += 1;
        }
        let moved = self.mouse_last != Some(pos) && self.mouse_moves >= 2;
        self.mouse_last = Some(pos);
        (moved || clicked).then_some((pos.0, pos.1, clicked))
    }

    fn launcher_action(&mut self, i: usize) {
        let Some(action) = self.launch.get(i).cloned() else { return };
        match action {
            Launch::Boot => self.boot(),
            Launch::Recent(path) => {
                if path.is_file() {
                    self.cfg.last_dir = path.parent().map(Path::to_path_buf);
                    self.cfg.rom = Some(path);
                    self.boot();
                } else {
                    self.cfg.recent.retain(|r| *r != path);
                    let _ = self.cfg.save();
                    self.refresh_launcher();
                    self.toast("That game is no longer there");
                }
            }
            Launch::Browse => {
                let start = self
                    .cfg
                    .last_dir
                    .clone()
                    .filter(|d| d.is_dir())
                    .or_else(std::env::home_dir)
                    .unwrap_or_else(|| PathBuf::from("/"));
                let browser = Browser::new("Choose a game (.gb/.gbc/.gba/.zip)", &start).only(&["gb", "gbc", "gba", "zip"]);
                self.screen = Screen::Browse(Box::new(browser));
            }
            Launch::LoadState => self.refresh_slots(false),
            Launch::Scale => {
                let s = self.next_scale();
                self.set_scale(s);
                self.refresh_launcher();
            }
            Launch::Picture => {
                self.next_filter();
                self.refresh_launcher();
            }
            Launch::Controls => self.screen = Screen::Help,
            Launch::Quit => self.quit = true,
        }
    }

    fn pause_action(&mut self, i: usize) {
        match i {
            0 => self.screen = Screen::Running,
            1 => self.refresh_slots(true),
            2 => self.refresh_slots(false),
            3 => self.screenshot(),
            4 => {
                self.rewind.clear();
                if let Some(g) = &mut self.game {
                    g.reset();
                    self.frame = g.picture();
                    self.frame_gen += 1;
                }
                self.screen = Screen::Running;
            }
            5 => {
                self.cfg.status = !self.cfg.status;
                let _ = self.cfg.save();
                self.refresh_pause();
            }
            6 => {
                self.cfg.sound = !self.cfg.sound;
                self.open_sound();
                let _ = self.cfg.save();
                self.refresh_pause();
            }
            7 => {
                self.set_boost(next_speed(self.boost));
                self.refresh_pause();
            }
            8 => {
                self.cfg.fps_cap = self.cfg.next_fps_cap();
                self.set_boost(self.boost);
                let _ = self.cfg.save();
                self.refresh_pause();
            }
            9 => {
                let s = self.next_scale();
                self.set_scale(s);
                self.refresh_pause();
            }
            10 => {
                self.next_filter();
                self.refresh_pause();
            }
            11 => self.show_cheats(),
            12 => self.screen = Screen::Help,
            13 => {
                self.set_machine(None);
                self.refresh_launcher();
                self.screen = Screen::Launcher;
            }
            _ => self.quit = true,
        }
    }

    fn next_filter(&mut self) {
        self.cfg.filter = self.cfg.filter.next();
        let _ = self.cfg.save();
    }

    fn cheat_path(&self) -> Option<PathBuf> {
        let stem = self.cfg.rom.as_ref()?.file_stem()?.to_string_lossy().into_owned();
        Some(config::dir().join("cheats").join(format!("{stem}.cheats")))
    }

    fn show_cheats(&mut self) {
        self.cheat_menu.title = self.cheats.title().into();
        self.cheat_menu.set_items(self.cheats.items());
        self.screen = Screen::Cheats;
    }

    /// The cheat list changed: give it to the machine and keep it on disk.
    fn cheats_changed(&mut self) {
        let path = self.cheat_path();
        if let Some(g) = self.game.as_mut() {
            g.set_cheats(&self.cheats.codes());
        }
        if let Some(path) = path
            && let Err(e) = super::config::write_file(&path, self.cheats.to_text().as_bytes())
        {
            self.toast(format!("Cheats not saved: {e}"));
        }
        self.show_cheats();
    }

    /// A letter typed while a new cheat is being asked for.
    fn typed(&mut self, c: char) {
        if let Screen::TypeCheat(text) = &mut self.screen
            && text.len() < 60
        {
            text.push(c);
        }
    }

    /// The last frame, doubled into `fb` over the background; `dim` darkens it
    /// behind a menu.
    fn draw_game(&mut self, dim: bool) {
        draw::fill(&mut self.fb, 0, 0, W, H, color::BG);
        blit(&self.frame, &mut self.fb);
        if dim {
            draw::shade(&mut self.fb, 0, 0, W, H, color::BG, DIM);
        }
        self.layer = if dim { Layer::Dimmed } else { Layer::Game };
    }

    /// Show `fb`, through the picture filter where it shows the game.
    fn present(&mut self) -> Result<(), String> {
        let r = render_factor(self.cfg.scale);
        let filtered = self.layer != Layer::None && self.cfg.filter != Filter::Nearest;
        if r == 1 && !filtered {
            return self
                .win
                .update_with_buffer(self.fb.as_u32_slice(), W, H)
                .map_err(|e| format!("present: {e}"));
        }
        let (fw, fh) = (self.frame.width(), self.frame.height());
        let hi = if filtered {
            let key = (self.frame_gen, self.cfg.filter, r);
            if self.scaled != Some(key) {
                self.scaler.filter = self.cfg.filter;
                self.scaler.run(self.frame.as_u32_slice(), fw, fh, 2 * r);
                self.scaled = Some(key);
            }
            Some(self.scaler.output())
        } else {
            None
        };
        let dim = (self.layer == Layer::Dimmed).then_some(DIM);
        compose(
            self.fb.as_u32_slice(),
            Picture { pixels: self.frame.as_u32_slice(), w: fw, h: fh },
            hi,
            dim,
            r,
            &mut self.out,
        );
        self.win
            .update_with_buffer(&self.out, W * r, H * r)
            .map_err(|e| format!("present: {e}"))
    }

    /// A file chosen in the browser: play it. If it will not load, the
    /// previous game stays chosen and the toast says why.
    fn picked(&mut self, path: PathBuf) {
        self.cfg.last_dir = path.parent().map(Path::to_path_buf);
        let before = self.cfg.rom.replace(path);
        self.screen = Screen::Launcher;
        self.boot();
        if !matches!(self.screen, Screen::Running) {
            self.cfg.rom = before;
        }
        let _ = self.cfg.save();
        self.refresh_launcher();
        self.launcher.selected = 0;
    }

    fn frame(&mut self) -> Result<(), String> {
        let pressed = self.win.get_keys_pressed(KeyRepeat::Yes);
        // While a cheat code is being typed, letters go into the text box.
        let typing = matches!(self.screen, Screen::TypeCheat(_));
        let mut keys: Vec<UiKey> = Vec::new();
        let shift = self.win.is_key_down(Key::LeftShift) || self.win.is_key_down(Key::RightShift);
        if typing {
            for &key in &pressed {
                if let Some(c) = letter(key, shift) {
                    self.typed(c);
                } else if key == Key::Backspace {
                    if let Screen::TypeCheat(text) = &mut self.screen { text.pop(); }
                } else if let Some(k) = ui_key(key) {
                    keys.push(k);
                }
            }
        } else {
            keys.extend(pressed.into_iter().filter_map(ui_key));
        }
        self.pad_before = self.pad;
        self.pad = self.pads.poll();
        let mut pad_keys = self.pad.menu_keys(self.pad_before);
        if matches!(self.screen, Screen::Launcher) {
            // B backs out of menus, but must not quit the app.
            pad_keys.retain(|k| *k != UiKey::Escape);
        }
        keys.extend(pad_keys);
        if matches!(self.screen, Screen::Running) {
            keys.clear();
        }
        let mouse = self.mouse();
        self.layer = Layer::None;
        let screen = std::mem::replace(&mut self.screen, Screen::Launcher);
        self.screen = match screen {
            Screen::Launcher => {
                let mut ev = Event::None;
                for k in keys {
                    ev = self.launcher.key(k);
                    if ev != Event::None {
                        break;
                    }
                }
                if let (Event::None, Some((x, y, c))) = (&ev, mouse) {
                    ev = self.launcher.mouse(x, y, c);
                }
                match ev {
                    Event::Activate(i) => self.launcher_action(i),
                    Event::Cancel => self.quit = true,
                    Event::None => {}
                }
                if matches!(self.screen, Screen::Launcher) {
                    self.draw_launcher();
                }
                std::mem::replace(&mut self.screen, Screen::Launcher)
            }
            Screen::Browse(mut b) => {
                let mut pick = Pick::None;
                for k in keys {
                    pick = b.key(k);
                    if pick != Pick::None {
                        break;
                    }
                }
                if let (Pick::None, Some((x, y, c))) = (&pick, mouse) {
                    pick = b.mouse(x, y, c);
                }
                match pick {
                    Pick::File(p) => {
                        // Boots the game, or stays on the launcher with
                        // the reason if it cannot.
                        self.picked(p);
                        if matches!(self.screen, Screen::Launcher) {
                            self.draw_launcher();
                        }
                        std::mem::replace(&mut self.screen, Screen::Launcher)
                    }
                    Pick::Cancel => {
                        self.draw_launcher();
                        Screen::Launcher
                    }
                    Pick::None => {
                        draw::fill(&mut self.fb, 0, 0, W, H, color::BG);
                        b.draw(&mut self.fb, 2);
                        Screen::Browse(b)
                    }
                }
            }
            Screen::Running => {
                let pressed = |k| self.win.is_key_pressed(k, KeyRepeat::No);
                let (save, load, shot, filter, speed) =
                    (pressed(Key::F5), pressed(Key::F9), pressed(Key::F12), pressed(Key::F2), pressed(Key::F));
                if save {
                    self.save_slot(1);
                }
                if load {
                    self.load_slot(1);
                }
                if shot {
                    self.screenshot();
                }
                if filter {
                    self.next_filter();
                    self.toast(format!("Filter: {}", self.cfg.filter.label()));
                }
                if speed {
                    self.set_boost(next_speed(self.boost));
                    let sound = if self.boost > 1 { " (sound off)" } else { "" };
                    self.toast(format!("Speed: {}{sound}", speed_label(self.boost)));
                }
                if self.win.is_key_pressed(Key::Escape, KeyRepeat::No)
                    || self.win.is_key_pressed(Key::P, KeyRepeat::No)
                    || self.pad.menu_combo(self.pad_before)
                {
                    self.refresh_pause();
                    self.pause.selected = 0;
                    self.paused_at = Instant::now();
                    Screen::Paused
                } else {
                    // emulate() sets Launcher when there is no machine; the
                    // replace below then returns whatever it settled on.
                    self.screen = Screen::Running;
                    self.emulate(Duration::from_millis(16));
                    self.draw_game(false);
                    if self.cfg.status {
                        self.draw_status();
                    }
                    std::mem::replace(&mut self.screen, Screen::Running)
                }
            }
            Screen::Paused => {
                // The match below may switch screens (Resume, Cheats, Help,
                // Back to launcher); keep Paused unless something changed it.
                self.screen = Screen::Paused;
                // The Escape that opened the menu may still be held (and
                // repeating): don't let it immediately close it again.
                if self.paused_at.elapsed() < Duration::from_millis(250) {
                    keys.retain(|k| *k != UiKey::Escape);
                }
                let mut ev = Event::None;
                for k in keys {
                    ev = self.pause.key(k);
                    if ev != Event::None {
                        break;
                    }
                }
                if let (Event::None, Some((x, y, c))) = (&ev, mouse) {
                    ev = self.pause.mouse(x, y, c);
                }
                match ev {
                    Event::Activate(i) => self.pause_action(i),
                    Event::Cancel => self.screen = Screen::Running,
                    Event::None => {}
                }
                self.draw_game(true);
                self.pause.draw(&mut self.fb, 14, 2, true);
                std::mem::replace(&mut self.screen, Screen::Paused)
            }
            Screen::Slots { save } => {
                let mut ev = Event::None;
                for k in keys {
                    ev = self.slots.key(k);
                    if ev != Event::None {
                        break;
                    }
                }
                if let (Event::None, Some((x, y, c))) = (&ev, mouse) {
                    ev = self.slots.mouse(x, y, c);
                }
                let back = if self.game.is_some() {
                    Screen::Paused
                } else {
                    Screen::Launcher
                };
                match ev {
                    Event::Activate(i) => {
                        // A successful load switches to Running from inside
                        // load_slot; a save goes back to the pause menu.
                        self.screen = back;
                        if save {
                            self.save_slot(i + 1);
                        } else {
                            self.load_slot(i + 1);
                        }
                        self.refresh_pause();
                        std::mem::replace(&mut self.screen, Screen::Launcher)
                    }
                    Event::Cancel => back,
                    Event::None => {
                        if self.game.is_some() {
                            self.draw_game(true);
                        } else {
                            draw::fill(&mut self.fb, 0, 0, W, H, color::BG);
                        }
                        self.slots.draw(&mut self.fb, SLOTS, 2, true);
                        Screen::Slots { save }
                    }
                }
            }
            Screen::Help => {
                self.draw_help();
                let back = if self.game.is_some() { Screen::Paused } else { Screen::Launcher };
                if !keys.is_empty() || mouse.is_some() {
                    self.screen = back;
                }
                if matches!(self.screen, Screen::Launcher) {
                    self.draw_launcher();
                }
                std::mem::replace(&mut self.screen, Screen::Launcher)
            }
            Screen::Cheats => {
                let mut ev = Event::None;
                for k in keys {
                    ev = self.cheat_menu.key(k);
                    if ev != Event::None {
                        break;
                    }
                }
                if let (Event::None, Some((x, y, c))) = (&ev, mouse) {
                    ev = self.cheat_menu.mouse(x, y, c);
                }
                match ev {
                    Event::Activate(i) => match self.cheats.choose(i) {
                        Choice::Changed => {
                            self.cheats_changed();
                            Screen::Cheats
                        }
                        Choice::Add => Screen::TypeCheat(String::new()),
                        Choice::Nothing => {
                            self.show_cheats();
                            Screen::Cheats
                        }
                    },
                    Event::Cancel => {
                        if self.cheats.back() {
                            self.show_cheats();
                            Screen::Cheats
                        } else {
                            Screen::Paused
                        }
                    }
                    Event::None => {
                        self.draw_game(true);
                        self.cheat_menu.draw(&mut self.fb, 14, 2, true);
                        Screen::Cheats
                    }
                }
            }
            Screen::TypeCheat(text) => {
                // The code ends at the first space.
                let submitting = keys.contains(&UiKey::Enter);
                let cancelling = keys.contains(&UiKey::Escape);
                let mut next = Screen::TypeCheat(text.clone());
                if cancelling {
                    self.show_cheats();
                    next = Screen::Cheats;
                } else if submitting {
                    let (code, name) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
                    match self.cheats.add(code, name) {
                        Ok(()) => {
                            self.cheats_changed();
                            next = Screen::Cheats;
                        }
                        Err(e) => self.toast(e),
                    }
                }
                if matches!(next, Screen::TypeCheat(_)) {
                    self.draw_game(true);
                    let mut menu = Menu::new("Add a code", Vec::new());
                    menu.highlight = false;
                    menu.min_width = draw::text_width("Type a code, then a name if you like:", 2);
                    let lines = [
                        format!("{text}_"),
                        String::new(),
                        "Type a code, then a name if you like:".into(),
                        "01FF16D0 Infinite lives   Esc: cancel".into(),
                        String::new(),
                        "Enter: add".into(),
                    ];
                    menu.draw(&mut self.fb, lines.len(), 2, true);
                } else if matches!(next, Screen::Cheats) {
                    self.draw_game(true);
                    self.cheat_menu.draw(&mut self.fb, 14, 2, true);
                }
                next
            }
        };
        if self.cfg.status {
            self.draw_status();
        }
        self.draw_toast();
        self.present()
    }
}

/// Where a `w`x`h` game picture sits in `fb`: doubled and centred.
fn game_origin(w: usize, h: usize) -> (usize, usize) {
    ((W - w * 2) / 2, (H - h * 2) / 2)
}

/// One game picture for [`compose`]: the game's own packed pixels and size.
struct Picture<'a> {
    pixels: &'a [u32],
    w: usize,
    h: usize,
}

/// Compose the window image: the UI surface, enlarged `r` times, with the
/// game area replaced by the filtered picture (`hi`) when given, and dimmed
/// when a menu is open.
fn compose(
    fb: &[u32],
    game: Picture<'_>,
    hi: Option<&[u32]>,
    dim: Option<u32>,
    r: usize,
    out: &mut Vec<u32>,
) {
    let Picture { pixels: frame, w: fw, h: fh } = game;
    let ow = W * r;
    out.clear();
    out.resize(ow * H * r, 0);
    let shown = |g: u32| dim.map_or(g, |a| draw::mix(g, color::BG, a));
    let hw = fw * 2 * r;
    let (gx, gy) = game_origin(fw, fh);
    for y in 0..H {
        let line = &fb[y * W..][..W];
        let in_rows = (gy..gy + fh * 2).contains(&y);
        for (x, &p) in line.iter().enumerate() {
            let base = y * r * ow + x * r;
            let in_game = in_rows && (gx..gx + fw * 2).contains(&x);
            // A surface pixel that still shows the blitted game is replaced
            // by the filtered picture; anything a menu drew on top stays.
            let same = in_game && p == shown(frame[((y - gy) / 2) * fw + (x - gx) / 2]);
            match hi {
                Some(hi) if same => {
                    let hy = (y - gy) * r;
                    let hx = (x - gx) * r;
                    for dy in 0..r {
                        let row = base + dy * ow;
                        for dx in 0..r {
                            out[row + dx] = shown(hi[(hy + dy) * hw + hx + dx]);
                        }
                    }
                }
                _ => {
                    for dy in 0..r {
                        out[base + dy * ow..][..r].fill(p);
                    }
                }
            }
        }
    }
}

/// Draw `frame` into `dst`, centred and doubled (2x blit).
fn blit(frame: &Framebuffer, dst: &mut Framebuffer) {
    let (gx, gy) = game_origin(frame.width(), frame.height());
    for y in 0..frame.height() {
        for x in 0..frame.width() {
            let p = frame.pixel(x, y);
            for sy in 0..2 {
                for sx in 0..2 {
                    dst.set_pixel(gx + x * 2 + sx, gy + y * 2 + sy, p);
                }
            }
        }
    }
}

fn human_age(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// Run the front end. `rom` (from the CLI) overrides the saved setting; with
/// one present the ROM boots straight away.
pub fn run(rom: Option<PathBuf>) -> Result<(), String> {
    let mut cfg = Config::load();
    let direct = rom.is_some();
    let full = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
    if let Some(p) = rom {
        cfg.rom = Some(full(p));
    }
    let mut app = App::new(cfg)?;
    if direct {
        app.boot();
    }
    let mut end = Ok(());
    while app.win.is_open() && !app.quit && end.is_ok() {
        end = app.frame();
    }
    app.flush_battery();
    let _ = app.cfg.save();
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> Framebuffer {
        let mut f = Framebuffer::new(GB_W, GB_H);
        for y in 0..GB_H {
            for x in 0..GB_W {
                f.set_pixel(x, y, ((x * 7 + y * 13) as u32) << 8);
            }
        }
        f
    }

    #[test]
    fn compose_takes_the_filtered_game_and_keeps_ui_pixels() {
        let frame = game();
        let mut fb = Framebuffer::new(W, H);
        blit(&frame, &mut fb);
        fb.set_pixel(10, 20, 0xabcdef); // a UI pixel over the game
        let hi: Vec<u32> = (0..GB_W * 2 * 2 * GB_H * 2 * 2).map(|i| i as u32 | 0x0100_0000).collect();
        let (gx, gy) = game_origin(GB_W, GB_H);
        let mut out = Vec::new();
        compose(fb.as_u32_slice(), Picture { pixels: frame.as_u32_slice(), w: GB_W, h: GB_H }, Some(&hi), None, 2, &mut out);
        assert_eq!(out.len(), W * 2 * H * 2);
        // Game pixels come from the filtered picture.
        assert_eq!(out[gy * 2 * W * 2 + gx * 2], hi[0]);
        // UI pixels are enlarged as they are.
        assert_eq!(out[40 * W * 2 + 20], 0xabcdef);
    }

    #[test]
    fn compose_without_a_filter_enlarges_everything() {
        let frame = game();
        let mut fb = Framebuffer::new(W, H);
        blit(&frame, &mut fb);
        let mut out = Vec::new();
        compose(fb.as_u32_slice(), Picture { pixels: frame.as_u32_slice(), w: GB_W, h: GB_H }, None, None, 2, &mut out);
        assert_eq!(out[2 * W * 2 + 3], fb.pixel(1, 1));
    }

    #[test]
    fn a_gba_picture_fits_the_surface_doubled_and_centred() {
        let (gx, gy) = game_origin(GBA_W, GBA_H);
        assert_eq!((gx, gy), ((W - 480) / 2, (H - 320) / 2));
        assert!(gx + GBA_W * 2 <= W, "GBA width fits");
        assert!(gy + GBA_H * 2 <= H, "GBA height fits");
        let mut frame = Framebuffer::new(GBA_W, GBA_H);
        for y in 0..GBA_H {
            for x in 0..GBA_W {
                frame.set_pixel(x, y, (x + y * 2) as u32);
            }
        }
        let mut fb = Framebuffer::new(W, H);
        blit(&frame, &mut fb);
        // The first doubled game pixel sits at the origin for that picture.
        assert_eq!(fb.pixel(gx, gy), frame.pixel(0, 0));
        assert_eq!(fb.pixel(gx + 1, gy + 1), frame.pixel(0, 0));
        assert_eq!(fb.pixel(gx + GBA_W * 2 - 1, gy + GBA_H * 2 - 1), frame.pixel(GBA_W - 1, GBA_H - 1));
        // A filtered compose replaces the game area for the GBA size too.
        let hi: Vec<u32> = (0..GBA_W * 2 * 2 * GBA_H * 2 * 2).map(|i| i as u32 | 0x0200_0000).collect();
        let mut out = Vec::new();
        compose(fb.as_u32_slice(), Picture { pixels: frame.as_u32_slice(), w: GBA_W, h: GBA_H }, Some(&hi), None, 2, &mut out);
        assert_eq!(out[gy * 2 * W * 2 + gx * 2], hi[0]);
    }

    #[test]
    fn a_gba_pad_reads_q_and_w_as_l_and_r() {
        let pad = PadButtons(PadButtons::SOUTH | PadButtons::LB);
        // No window here: the keyboard half is empty, the pad half maps.
        let bits = gba_pad_keys(pad);
        assert_eq!(bits & gba::key::B, gba::key::B);
        assert_eq!(bits & gba::key::L, gba::key::L);
        assert_eq!(bits & gba::key::A, 0);
    }

    #[test]
    fn typing_a_cheat_maps_keys_to_characters() {
        assert_eq!(letter(Key::A, false), Some('a'));
        assert_eq!(letter(Key::A, true), Some('A'));
        assert_eq!(letter(Key::Key5, false), Some('5'));
        assert_eq!(letter(Key::Minus, false), Some('-'));
        assert_eq!(letter(Key::Equal, false), Some('+'));
        assert_eq!(letter(Key::Space, false), Some(' '));
        assert_eq!(letter(Key::Escape, false), None);
    }
}

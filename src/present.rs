//! Optional window presenter. The default build is GUI-free.

#[cfg(feature = "window")]
use crate::gba;
use crate::gba::Gba;
use crate::machine::Machine;
use crate::video::Filter;

#[cfg(not(feature = "window"))]
const NO_WINDOW: &str = "this build has no window support; rebuild with `--features window`";

/// Run `frames` frames of a Game Boy game in a window, capped at `fps`
/// (0 = no cap), shown through `filter`.
pub fn run_window(
    machine: &mut Machine,
    frames: u64,
    scale: u32,
    fps: f64,
    filter: Filter,
) -> Result<(), String> {
    #[cfg(feature = "window")]
    {
        let (w, h) = (crate::frame::WIDTH, crate::frame::HEIGHT);
        let mut win = Win::open(w, h, scale, frames, fps, filter)?;
        while win.tick() {
            machine.set_buttons(win.pad_gb());
            machine.run_frame();
            win.show(machine.frame(), machine.frame_width())?;
        }
        Ok(())
    }
    #[cfg(not(feature = "window"))]
    {
        let _ = (machine, frames, scale, fps, filter);
        Err(NO_WINDOW.into())
    }
}

/// The same window for a Game Boy Advance game (240x160).
pub fn run_window_gba(
    gba: &mut Gba,
    frames: u64,
    scale: u32,
    fps: f64,
    filter: Filter,
) -> Result<(), String> {
    #[cfg(feature = "window")]
    {
        let (w, h) = (crate::gba::SCREEN_W, crate::gba::SCREEN_H);
        let mut win = Win::open(w, h, scale, frames, fps, filter)?;
        while win.tick() {
            let pad = win.pad_gba();
            gba.set_buttons(pad);
            gba.run_frame();
            win.show(gba.frame(), gba.frame_width())?;
        }
        Ok(())
    }
    #[cfg(not(feature = "window"))]
    {
        let _ = (gba, frames, scale, fps, filter);
        Err(NO_WINDOW.into())
    }
}

/// The window loop both systems share: a fixed-size picture, a pad read from
/// the keyboard, the picture filter and the frame pacing.
#[cfg(feature = "window")]
struct Win {
    window: minifb::Window,
    pixels: Vec<u32>,
    scaler: crate::video::Scaler,
    factor: usize,
    period: Option<std::time::Duration>,
    next: std::time::Instant,
    frames: u64,
    done: u64,
    w: usize,
    h: usize,
}

#[cfg(feature = "window")]
impl Win {
    fn open(
        w: usize,
        h: usize,
        scale: u32,
        frames: u64,
        fps: f64,
        filter: Filter,
    ) -> Result<Self, String> {
        let factor = scale.max(1) as usize;
        let mut window = minifb::Window::new(
            &format!("ezgb {}", env!("CARGO_PKG_VERSION")),
            w * factor,
            h * factor,
            minifb::WindowOptions {
                resize: true,
                scale: minifb::Scale::X1,
                ..Default::default()
            },
        )
        .map_err(|e| format!("cannot open window: {e}"))?;
        window.set_target_fps(0);
        Ok(Self {
            window,
            pixels: vec![0u32; w * factor * h * factor],
            scaler: crate::video::Scaler::new(filter),
            factor,
            period: (fps > 0.0).then(|| std::time::Duration::from_secs_f64(1.0 / fps)),
            next: std::time::Instant::now(),
            frames,
            done: 0,
            w,
            h,
        })
    }

    /// Wait for the next frame if it is due; false once the frames are run
    /// or the window is closed.
    fn tick(&mut self) -> bool {
        if !self.window.is_open() || (self.frames != 0 && self.done >= self.frames) {
            return false;
        }
        if let Some(p) = self.period {
            let now = std::time::Instant::now();
            if now < self.next {
                std::thread::sleep(self.next - now);
            }
            self.next += p;
        }
        self.done += 1;
        true
    }

    /// Keys held, in the Game Boy's own button mask.
    fn pad_gb(&self) -> u8 {
        use crate::machine::button;
        let map = [
            (minifb::Key::Z, button::B),
            (minifb::Key::X, button::A),
            (minifb::Key::RightShift, button::SELECT),
            (minifb::Key::Backspace, button::SELECT),
            (minifb::Key::Enter, button::START),
            (minifb::Key::Up, button::UP),
            (minifb::Key::Down, button::DOWN),
            (minifb::Key::Left, button::LEFT),
            (minifb::Key::Right, button::RIGHT),
        ];
        map.iter().filter(|(k, _)| self.window.is_key_down(*k)).fold(0u8, |p, (_, b)| p | b)
    }

    /// Keys held, in the Game Boy Advance's own button mask (Q/W are L/R).
    fn pad_gba(&self) -> u16 {
        let map = [
            (minifb::Key::Z, gba::key::B),
            (minifb::Key::X, gba::key::A),
            (minifb::Key::RightShift, gba::key::SELECT),
            (minifb::Key::Backspace, gba::key::SELECT),
            (minifb::Key::Enter, gba::key::START),
            (minifb::Key::Up, gba::key::UP),
            (minifb::Key::Down, gba::key::DOWN),
            (minifb::Key::Left, gba::key::LEFT),
            (minifb::Key::Right, gba::key::RIGHT),
            (minifb::Key::Q, gba::key::L),
            (minifb::Key::W, gba::key::R),
        ];
        map.iter().filter(|(k, _)| self.window.is_key_down(*k)).fold(0u16, |p, (_, b)| p | b)
    }

    /// Put one frame's picture (`width` x `fh` packed pixels) on the screen.
    fn show(&mut self, packed: &[u32], width: usize) -> Result<(), String> {
        let fh = packed.len() / width;
        if self.factor == 1 && self.scaler.filter == Filter::Nearest {
            self.pixels.copy_from_slice(&packed[..self.w * self.h]);
        } else {
            let out = self.scaler.run(packed, width, fh, self.factor);
            self.pixels.copy_from_slice(&out[..self.w * self.factor * self.h * self.factor]);
        }
        self.window
            .update_with_buffer(&self.pixels, self.w * self.factor, self.h * self.factor)
            .map_err(|e| format!("window update failed: {e}"))
    }
}

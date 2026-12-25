//! A running game, whichever console it is for: what the front ends, rewind
//! and the command line need to know about it.

use std::path::Path;

use crate::cartridge::Cartridge;
use crate::cheat::Code;
use crate::gba::{self, Gba, GbaCart};
use crate::machine::Machine;
use crate::{ppu, romzip};

/// Buttons held, for either console: the bits of [`gba::key`]. A Game Boy
/// has no L and R.
pub type Pad = u16;

/// The same buttons as [`crate::machine::button`] bits.
pub fn gb_pad(pad: Pad) -> u8 {
    (pad >> 4 & 0x0f | (pad & 0x0f) << 4) as u8
}

/// Seconds since 1970, for the clocks in cartridges.
pub fn unix_time() -> u64 {
    std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs())
}

pub enum Console {
    Gb(Box<Machine>),
    Gba(Box<Gba>),
}

impl Console {
    /// Start the game in `image`, which came from a file called `name`.
    pub fn from_image(name: &Path, image: &[u8]) -> Result<Self, String> {
        if romzip::is_gba(name, image) {
            Ok(Self::Gba(Box::new(Gba::new(GbaCart::from_image(image)?))))
        } else {
            Ok(Self::Gb(Box::new(Machine::new(Cartridge::from_image(image)?))))
        }
    }

    pub fn is_gba(&self) -> bool {
        matches!(self, Self::Gba(_))
    }

    /// Width and height of the picture.
    pub fn size(&self) -> (usize, usize) {
        match self {
            Self::Gb(_) => (ppu::SCREEN_W, ppu::SCREEN_H),
            Self::Gba(_) => (gba::SCREEN_W, gba::SCREEN_H),
        }
    }

    /// The picture, 0x00RRGGBB, row by row.
    pub fn frame(&self) -> &[u32] {
        match self {
            Self::Gb(m) => m.frame(),
            Self::Gba(g) => g.frame(),
        }
    }

    pub fn frames_run(&self) -> u64 {
        match self {
            Self::Gb(m) => m.frames_run,
            Self::Gba(g) => g.frames_run(),
        }
    }

    pub fn set_pad(&mut self, pad: Pad) {
        match self {
            Self::Gb(m) => m.set_buttons(gb_pad(pad)),
            Self::Gba(g) => g.set_buttons(pad),
        }
    }

    pub fn run_frame(&mut self) {
        match self {
            Self::Gb(m) => m.run_frame(),
            Self::Gba(g) => g.run_frame(),
        }
    }

    pub fn reset(&mut self) {
        match self {
            Self::Gb(m) => m.reset(),
            Self::Gba(g) => g.reset(),
        }
    }

    /// Append the sound made since the last call to `out`, 44.1 kHz stereo.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        match self {
            Self::Gb(m) => m.drain_into(out),
            Self::Gba(g) => g.drain_into(out),
        }
    }

    /// Whether to make sound at all. A game runs faster without.
    pub fn set_capture(&mut self, on: bool) {
        match self {
            Self::Gb(m) => m.apu.set_capture(on),
            Self::Gba(g) => g.bus.sound.set_capture(on),
        }
    }

    /// Use these cheats and no others.
    pub fn set_cheats(&mut self, codes: &[Code]) {
        match self {
            Self::Gb(m) => m.set_cheats(codes),
            Self::Gba(g) => g.set_cheats(codes),
        }
    }

    // ---- save states -----------------------------------------------------

    pub fn save(&self) -> Vec<u8> {
        match self {
            Self::Gb(m) => m.save(),
            Self::Gba(g) => g.save(),
        }
    }

    /// A state without the picture, written over `buffer`.
    pub fn snapshot_into(&self, buffer: Vec<u8>) -> Vec<u8> {
        match self {
            Self::Gb(m) => m.snapshot_into(buffer),
            Self::Gba(g) => g.snapshot_into(buffer),
        }
    }

    /// Load a state. When it is no good, the game goes on as it was.
    pub fn load(&mut self, state: &[u8]) -> Result<(), String> {
        let before = self.save();
        let result = self.load_unchecked(state);
        if result.is_err() {
            self.load_unchecked(&before).expect("the game's own state loads");
        }
        result
    }

    /// [`Self::load`] for a state this very game made.
    pub(crate) fn load_unchecked(&mut self, state: &[u8]) -> Result<(), String> {
        match self {
            Self::Gb(m) => m.load(state),
            Self::Gba(g) => g.load(state),
        }
    }

    // ---- the cartridge's own save ------------------------------------------

    /// What the cartridge keeps without power, at `now` (seconds since 1970).
    /// `None` when it keeps nothing.
    pub fn battery(&self, now: u64) -> Option<Vec<u8>> {
        match self {
            Self::Gb(m) => m.cart.battery.then(|| m.cart.battery_data(now)),
            Self::Gba(g) => (g.bus.cart.has_save() || g.bus.cart.clock.is_some()).then(|| g.bus.cart.battery_data(now)),
        }
    }

    /// Bytes that change when the game saves: [`Self::battery`] without the
    /// clock, which always moves.
    pub fn save_ram(&self) -> &[u8] {
        match self {
            Self::Gb(m) => &m.cart.sram,
            Self::Gba(g) => &g.bus.cart.sram,
        }
    }

    /// The cartridge has a clock, which goes on while the game is off.
    pub fn has_clock(&self) -> bool {
        match self {
            Self::Gb(m) => m.cart.has_clock,
            Self::Gba(g) => g.bus.cart.clock.is_some(),
        }
    }

    /// The game was away for this long: a clock in the cartridge went on.
    pub fn pass_time(&mut self, seconds: u64) {
        match self {
            Self::Gb(m) => m.cart.run_seconds(seconds),
            Self::Gba(g) => {
                if let Some(clock) = &mut g.bus.cart.clock {
                    clock.run_seconds(seconds);
                }
            }
        }
    }

    /// A new game: a clock that knows the date is right. A Game Boy's only
    /// counts days, from the first.
    pub fn set_clock(&mut self, now: u64) {
        if let Self::Gba(g) = self
            && let Some(clock) = &mut g.bus.cart.clock
        {
            clock.set(now);
        }
    }

    /// Put a [`Self::battery`] back. Do this before the game runs.
    pub fn load_battery(&mut self, data: &[u8], now: u64) -> Result<(), String> {
        match self {
            Self::Gb(m) => m.cart.load_battery_data(data, Some(now)),
            Self::Gba(g) => g.bus.cart.load_battery_data(data, now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::button;

    #[test]
    fn one_pad_for_both_consoles() {
        for (key, gb) in [
            (gba::key::A, button::A),
            (gba::key::B, button::B),
            (gba::key::SELECT, button::SELECT),
            (gba::key::START, button::START),
            (gba::key::RIGHT, button::RIGHT),
            (gba::key::LEFT, button::LEFT),
            (gba::key::UP, button::UP),
            (gba::key::DOWN, button::DOWN),
            (gba::key::L | gba::key::R, 0),
        ] {
            assert_eq!(gb_pad(key), gb);
        }
    }

    #[test]
    fn a_bad_state_leaves_the_game_alone() {
        let mut c = Console::from_image(Path::new("x.gb"), &[0; 0x8000]).unwrap();
        c.run_frame();
        let state = c.save();
        let mut bad = state.clone();
        bad.truncate(state.len() / 2);
        c.run_frame();
        let now = c.save();
        assert!(c.load(&bad).is_err());
        assert!(c.save() == now);
        c.load(&state).unwrap();
        assert!(c.save() == state);
    }
}

//! ezgb — a Game Boy, Game Boy Color and Game Boy Advance emulator written
//! from scratch.
//!
//! The crate is split into hardware blocks. The binary is a thin CLI over
//! [`machine::Machine`].

#[macro_use]
mod dispatch;

pub mod apu;
pub mod arm7;
pub mod blip;
pub mod cartridge;
pub mod cli;
pub mod cheat;
pub mod console;
pub mod cpu;
pub mod fb;
pub mod frame;
pub mod gba;
pub mod gba_bios;
pub mod gba_cart;
pub mod gba_clock;
pub mod gba_ppu;
pub mod gba_sound;
pub mod machine;
pub mod pace;
pub mod ppu;
pub mod present;
pub mod rewind;
pub mod romzip;
pub mod state;
pub mod video;

pub mod ui;

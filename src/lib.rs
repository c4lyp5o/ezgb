//! ezgb — a Game Boy and Game Boy Color emulator written from scratch.
//!
//! The crate is split into hardware blocks. The binary is a thin CLI over
//! [`machine::Machine`].

pub mod apu;
pub mod arm7;
pub mod cartridge;
pub mod cli;
pub mod cheat;
pub mod cpu;
pub mod fb;
pub mod frame;
pub mod gba;
pub mod gba_sound;
pub mod machine;
pub mod pace;
pub mod ppu;
pub mod present;
pub mod rewind;
pub mod romzip;
pub mod state;
pub mod video;

#[cfg(feature = "window")]
pub mod ui;

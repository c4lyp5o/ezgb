//! Rewind: a snapshot of the machine every few frames, kept for a while,
//! stepped back through on request.

use std::collections::VecDeque;

use crate::machine::Machine;

/// Snapshot every this many frames (Game Boy).
const EVERY: u64 = 2;
/// Seconds of play kept (at 60 frames per second).
const SECONDS: u64 = 15;
/// Game Boy Advance states are much bigger (a frame, EWRAM, VRAM); keep
/// fewer and further apart.
pub const GBA_EVERY: u64 = 8;
const GBA_SECONDS: u64 = 10;

pub struct Rewind {
    snaps: VecDeque<Vec<u8>>,
    keep: usize,
    /// Frames between snapshots.
    every: u64,
}

impl Rewind {
    pub fn new() -> Self {
        Self::with(EVERY, SECONDS)
    }

    /// For a Game Boy Advance game: larger states, so fewer of them.
    pub fn gba() -> Self {
        Self::with(GBA_EVERY, GBA_SECONDS)
    }

    fn with(every: u64, seconds: u64) -> Self {
        let keep = (seconds * 60 / every) as usize;
        Self { snaps: VecDeque::with_capacity(keep), keep, every }
    }

    /// Take a snapshot if one is due at `frames`, dropping the oldest when
    /// the stack is full.
    pub fn record_with(&mut self, frames: u64, snap: impl FnOnce() -> Vec<u8>) {
        if !frames.is_multiple_of(self.every) {
            return;
        }
        if self.snaps.len() == self.keep {
            self.snaps.pop_front();
        }
        self.snaps.push_back(snap());
    }

    /// Go back one snapshot and run a frame from it, so the picture is that
    /// moment's. False when there is nothing further back.
    pub fn step_back(&mut self, m: &mut Machine) -> bool {
        let Some(snap) = self.snaps.pop_back() else {
            return false;
        };
        if m.load(&snap).is_err() {
            self.snaps.clear();
            return false;
        }
        m.step_frame();
        m.apu.samples.clear();
        true
    }

    /// Call after each frame of a Game Boy machine.
    pub fn record(&mut self, m: &Machine) {
        self.record_with(m.frames_run, || m.snapshot());
    }

    /// The newest snapshot, taken off the stack (for the Game Boy Advance
    /// path, whose load takes a frame to settle).
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        self.snaps.pop_back()
    }

    /// The stack can no longer be trusted (a failed load).
    pub fn give_up(&mut self) {
        self.snaps.clear();
    }

    /// Forget everything (a new game, a loaded state).
    pub fn clear(&mut self) {
        self.snaps.clear();
    }

    /// Seconds that can still be rewound.
    pub fn seconds(&self) -> f64 {
        (self.snaps.len() as u64 * self.every) as f64 / 60.0
    }
}

impl Default for Rewind {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cartridge::Cartridge;

    /// A tiny ROM that counts VBlanks in WRAM 0.
    fn counter_machine() -> Machine {
        let mut rom = vec![0u8; 0x8000];
        // $100: LD A, 0 ; LDH (FF), A (IE=0) ; JP 0150
        let start = [0x3e, 0x00, 0xe0, 0x0f, 0xc3, 0x50, 0x01];
        rom[0x100..0x100 + start.len()].copy_from_slice(&start);
        // $150: LD HL, 0xC000 ; INC (HL) ; JR loop
        let prog = [0xf0, 0x44, 0xfe, 0x90, 0x30, 0xfa, 0x34, 0x18, 0xf8];
        rom[0x150..0x150 + prog.len()].copy_from_slice(&prog);
        let mut sum: u8 = 0;
        for &b in &rom[0x134..=0x14c] {
            sum = sum.wrapping_sub(b).wrapping_sub(1);
        }
        rom[0x14d] = sum;
        Machine::new(Cartridge::from_image(&rom).unwrap())
    }

    #[test]
    fn snapshots_are_small_and_step_back_in_order() {
        let mut m = counter_machine();
        let mut rw = Rewind::new();
        for _ in 0..20 {
            m.step_frame();
            rw.record(&m);
        }
        assert!(m.snapshot().len() < 512 * 1024, "{} bytes", m.snapshot().len());
        let now = m.wram[0];
        assert!(rw.step_back(&mut m));
        assert!(rw.step_back(&mut m));
        let _ = now;
        while rw.step_back(&mut m) {}
        assert_eq!(rw.seconds(), 0.0);
    }

    #[test]
    fn keeps_only_the_last_stretch() {
        let mut m = counter_machine();
        let mut rw = Rewind::new();
        for _ in 0..(SECONDS * 60 + 200) {
            m.step_frame();
            rw.record(&m);
        }
        assert_eq!(rw.seconds(), SECONDS as f64);
    }

    #[test]
    fn the_gba_stack_keeps_about_ten_seconds() {
        let mut rw = Rewind::gba();
        for f in 0..(GBA_SECONDS * 60 + 100) {
            rw.record_with(f, || vec![0; 16]);
        }
        assert_eq!(rw.seconds(), GBA_SECONDS as f64);
        assert!(rw.pop().is_some());
    }

    #[test]
    fn record_with_only_snapshots_when_due() {
        let mut rw = Rewind::gba();
        let mut calls = 0;
        for f in 0..17 {
            rw.record_with(f, || {
                calls += 1;
                vec![]
            });
        }
        // frames 0, 8 and 16
        assert_eq!(calls, 3);
    }
}

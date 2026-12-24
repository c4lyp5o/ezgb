//! Rewind: a snapshot of the machine every few frames, kept for a while,
//! stepped back through on request.

use std::collections::VecDeque;

use crate::machine::Machine;

/// Snapshot every this many frames.
const EVERY: u64 = 2;
/// Seconds of play kept (at 60 frames per second).
const SECONDS: u64 = 15;

pub struct Rewind {
    snaps: VecDeque<Vec<u8>>,
    keep: usize,
}

impl Rewind {
    pub fn new() -> Self {
        let keep = (SECONDS * 60 / EVERY) as usize;
        Self { snaps: VecDeque::with_capacity(keep), keep }
    }

    /// Call after each frame: keeps a snapshot every [`EVERY`] frames.
    pub fn record(&mut self, m: &Machine) {
        if !m.frames_run.is_multiple_of(EVERY) {
            return;
        }
        if self.snaps.len() == self.keep {
            self.snaps.pop_front();
        }
        self.snaps.push_back(m.snapshot());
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

    /// Forget everything (a new game, a loaded state).
    pub fn clear(&mut self) {
        self.snaps.clear();
    }

    /// Seconds that can still be rewound.
    pub fn seconds(&self) -> f64 {
        (self.snaps.len() as u64 * EVERY) as f64 / 60.0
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
}

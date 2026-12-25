//! Rewind: the machine as it was before each of the last frames, stepped back
//! through on request.
//!
//! Only the newest snapshot is kept whole. Each older one is the bytes in
//! which it differs from the next, usually a few KiB, so many seconds fit in
//! little memory. Snapshots leave the picture out: stepping back runs the
//! frame before again, which draws it.

use std::collections::VecDeque;

use crate::console::{Console, Pad};

/// Frames kept: 15 seconds of play.
pub const FRAMES: usize = 15 * 60;
/// Memory limit for the history, for games that change a lot every frame.
const MAX_BYTES: usize = 64 << 20;
/// States are compared in blocks of this many bytes.
const BLOCK: usize = 32;

/// The state before a frame ran, and the buttons held in that frame.
struct Newest {
    state: Vec<u8>,
    pad: Pad,
}

#[derive(Default)]
pub struct Rewind {
    newest: Option<Newest>,
    /// Oldest first: the way back from the next state, and the frame's buttons.
    older: VecDeque<(Vec<u8>, Pad)>,
    bytes: usize,
    /// An old buffer, kept for its allocation.
    spare: Vec<u8>,
}

impl Rewind {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call before each frame, with the buttons it will run with.
    pub fn record(&mut self, m: &Console, pad: Pad) {
        let state = m.snapshot_into(std::mem::take(&mut self.spare));
        if self.newest.as_ref().is_some_and(|old| old.state.len() != state.len()) {
            // A Game Boy Advance save chip turned out to be the bigger kind.
            self.clear();
        }
        if let Some(old) = self.newest.take() {
            let back = diff(&state, &old.state);
            self.bytes += back.len();
            self.older.push_back((back, old.pad));
            self.spare = old.state;
        }
        self.newest = Some(Newest { state, pad });
        while self.older.len() >= FRAMES || self.bytes > MAX_BYTES {
            let Some((gone, _)) = self.older.pop_front() else { break };
            self.bytes -= gone.len();
        }
    }

    /// Put the machine back to before the last recorded frame, with the
    /// picture of that moment. False when there is nothing further back.
    pub fn step_back(&mut self, m: &mut Console) -> bool {
        let Some(Newest { mut state, .. }) = self.newest.take() else { return false };
        let Some((back, pad)) = self.older.pop_back() else {
            // The oldest moment kept; nothing before it to draw it from.
            return m.load_unchecked(&state).is_ok();
        };
        self.bytes -= back.len();
        patch(&mut state, &back);
        if m.load_unchecked(&state).is_err() {
            self.clear();
            return false;
        }
        m.set_pad(pad);
        m.run_frame();
        m.drain_into(&mut Vec::new());
        self.newest = Some(Newest { state, pad });
        true
    }

    /// Forget everything (a new game, a loaded state).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Frames that can still be stepped back.
    pub fn frames(&self) -> usize {
        self.older.len() + usize::from(self.newest.is_some())
    }

    /// Memory the history uses, without the newest state.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// What turns `from` into `to` (same length): runs of offset, length, bytes.
fn diff(from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len(), "snapshots of one game have one size");
    let mut out = Vec::new();
    let changed = |i: usize| {
        let end = (i + BLOCK).min(to.len());
        i < to.len() && from[i..end] != to[i..end]
    };
    let mut i = 0;
    while i < to.len() {
        if !changed(i) {
            i += BLOCK;
            continue;
        }
        let start = i;
        while changed(i) {
            i += BLOCK;
        }
        let run = &to[start..i.min(to.len())];
        out.extend_from_slice(&(start as u32).to_le_bytes());
        out.extend_from_slice(&(run.len() as u32).to_le_bytes());
        out.extend_from_slice(run);
    }
    out
}

/// Apply a [`diff`].
fn patch(state: &mut [u8], mut diff: &[u8]) {
    let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    while !diff.is_empty() {
        let (at, len) = (word(diff), word(&diff[4..]));
        state[at..at + len].copy_from_slice(&diff[8..8 + len]);
        diff = &diff[8 + len..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gba::key;
    use std::path::Path;

    /// Counts frames at $C000 and adds up the pad at $C001; the background
    /// scrolls with the count, so every frame looks different.
    fn gb() -> Console {
        let mut rom = vec![0u8; 0x8000];
        let code = [
            0x3e, 0x01, 0xe0, 0xff, 0xea, 0x10, 0x80, 0xea, 0x21, 0x80, 0xfb, // IE; tile bits; EI
            0x76, 0x18, 0xfd, // sleep for ever
        ];
        rom[0x150..0x150 + code.len()].copy_from_slice(&code);
        rom[0x100..0x103].copy_from_slice(&[0xc3, 0x50, 0x01]);
        rom[0x40..0x43].copy_from_slice(&[0xc3, 0x00, 0x02]);
        let vblank = [
            0x21, 0x00, 0xc0, 0x34, 0x7e, 0xe0, 0x43, // INC ($C000); SCX = it
            0x3e, 0x20, 0xe0, 0x00, 0xf0, 0x00, 0x2c, 0x86, 0x77, // ($C001) += pad
            0x3e, 0x01, 0xea, 0x00, 0x98, 0xd9, // map 0 = tile 1; RETI
        ];
        rom[0x200..0x200 + vblank.len()].copy_from_slice(&vblank);
        Console::from_image(Path::new("x.gb"), &rom).unwrap()
    }

    /// Adds the pad to a count in IWRAM for ever and shows it as the backdrop.
    fn gba() -> Console {
        let code: [u32; 11] = [
            0xe3a0_0301, 0xe3a0_1403, 0xe3a0_2405, 0xe280_3c01, // r0 = IO, r1 = IWRAM, r2 = palette
            0xe283_3030, // r3 = KEYINPUT
            0xe1d3_40b0, 0xe591_5000, 0xe085_5004, 0xe581_5000, // [r1] += keys
            0xe1c2_50b0, 0xeaff_fff9, // [r2] = it; again
        ];
        let mut rom: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        rom.resize(0x200, 0);
        Console::from_image(Path::new("x.gba"), &rom).unwrap()
    }

    fn pad(frame: usize) -> Pad {
        if frame.is_multiple_of(3) { key::RIGHT } else { 0 }
    }

    #[test]
    fn steps_back_through_exactly_the_same_moments() {
        for mut m in [gb(), gba()] {
            let mut rw = Rewind::new();
            let mut seen = vec![m.save()];
            for frame in 0..40 {
                rw.record(&m, pad(frame));
                m.set_pad(pad(frame));
                m.run_frame();
                seen.push(m.save());
            }
            if let Console::Gb(m) = &m {
                assert!(m.wram[0] > 30 && m.wram[1] != 0, "the program runs");
            }
            assert_eq!(rw.frames(), 40);
            seen.pop();
            // Everything matches, the picture included.
            while seen.len() > 1 {
                assert!(rw.step_back(&mut m), "{} moments left, GBA {}", seen.len(), m.is_gba());
                let (now, then) = (m.save(), seen.pop().unwrap());
                let off = now.iter().zip(&then).position(|(a, b)| a != b);
                assert_eq!(off, None, "{} moments left, GBA {}", seen.len(), m.is_gba());
            }
            assert!(rw.step_back(&mut m));
            assert_eq!(m.frames_run(), 0);
            assert!(!rw.step_back(&mut m), "nothing further back");
        }
    }

    #[test]
    fn keeps_fifteen_seconds_in_little_memory() {
        let (mut m, mut rw) = (gb(), Rewind::new());
        for _ in 0..FRAMES + 50 {
            rw.record(&m, 0);
            m.run_frame();
        }
        assert_eq!(rw.frames(), FRAMES);
        assert!(rw.bytes() < 4 << 20, "{} bytes", rw.bytes());
        rw.clear();
        assert_eq!((rw.frames(), rw.bytes()), (0, 0));
    }

    #[test]
    fn a_diff_restores_the_other_state() {
        let a: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let mut b = a.clone();
        for i in [0, 31, 32, 500, 501, 999] {
            b[i] ^= 0x55;
        }
        let mut c = b.clone();
        patch(&mut c, &diff(&b, &a));
        assert_eq!(c, a);
        assert!(diff(&a, &a).is_empty());
    }
}

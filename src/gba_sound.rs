//! Game Boy Advance sound: the Game Boy's four channels ([`Apu`], at a quarter
//! of the clock) and two channels of 8-bit samples, each a 32-byte queue that
//! a timer empties and DMA fills.

use crate::apu::{Apu, Model};
use crate::state::{Reader, Writer};

/// Register offsets from 0x04000000.
pub mod reg {
    pub const CNT_H: u32 = 0x082;
    pub const CNT_X: u32 = 0x084;
    pub const BIAS: u32 = 0x088;
    pub const WAVE_RAM: u32 = 0x090;
    pub const FIFO_A: u32 = 0x0a0;
    pub const FIFO_B: u32 = 0x0a4;
}

#[derive(Clone, Copy, Default)]
struct Fifo {
    queue: [i8; 32],
    start: u8,
    len: u8,
    /// The sample that sounds now.
    held: i8,
}

impl Fifo {
    fn push(&mut self, v: i8) {
        if self.len < 32 {
            self.queue[usize::from(self.start + self.len) % 32] = v;
            self.len += 1;
        }
    }

    fn pop(&mut self) {
        if self.len > 0 {
            self.held = self.queue[usize::from(self.start)];
            self.start = (self.start + 1) % 32;
            self.len -= 1;
        }
    }
}

/// The GBA sound hardware.
pub struct GbaSound {
    pub apu: Apu,
    /// CPU cycles that do not make a whole clock of the four channels yet.
    rest: u32,
    fifo: [Fifo; 2],
    /// SOUNDCNT_H and SOUNDBIAS.
    cnt_h: u16,
    bias: u16,
}

impl Default for GbaSound {
    fn default() -> Self {
        Self::new()
    }
}

/// The Game Boy register behind a byte offset, 0x60-0x9F.
fn gb_register(off: u32) -> Option<u16> {
    const MAP: [u8; 0x26] = [
        0x10, 0, 0x11, 0x12, 0x13, 0x14, 0, 0, 0x16, 0x17, 0, 0, 0x18, 0x19, 0, 0, // 0x60
        0x1a, 0, 0x1b, 0x1c, 0x1d, 0x1e, 0, 0, 0x20, 0x21, 0, 0, 0x22, 0x23, 0, 0, // 0x70
        0x24, 0x25, 0, 0, 0x26, 0, // 0x80
    ];
    match off {
        0x60..0x86 => Some(MAP[off as usize - 0x60]).filter(|&r| r != 0).map(|r| 0xff00 | u16::from(r)),
        0x90..0xa0 => Some(0xff30 | off as u16 & 0xf),
        _ => None,
    }
}

impl GbaSound {
    pub fn new() -> Self {
        let mut s = Self { apu: Apu::new(Model::Agb), rest: 0, fifo: [Fifo::default(); 2], cnt_h: 0, bias: 0x200 };
        s.mix();
        s
    }

    pub fn reset(&mut self) {
        let capture = self.apu.capture;
        *self = Self::new();
        self.apu.capture = capture;
    }

    /// Let `cycles` CPU cycles pass.
    pub fn run(&mut self, cycles: u32) {
        let t = self.rest + cycles;
        self.rest = t % 4;
        self.apu.run(t / 4);
    }

    pub fn read8(&self, off: u32) -> u8 {
        match off {
            0x82 | 0x83 => self.cnt_h.to_le_bytes()[off as usize & 1],
            0x88 | 0x89 => self.bias.to_le_bytes()[off as usize & 1],
            _ => gb_register(off).map_or(0, |r| self.apu.read_plain(r)),
        }
    }

    pub fn write8(&mut self, off: u32, value: u8) {
        match off {
            0x82 => self.cnt_h = self.cnt_h & 0xff00 | u16::from(value & 0x0f),
            0x83 => {
                self.cnt_h = self.cnt_h & 0x00ff | u16::from(value & 0x77) << 8;
                for (i, reset) in [0x08, 0x80].into_iter().enumerate() {
                    if value & reset != 0 {
                        self.fifo[i] = Fifo::default();
                    }
                }
            }
            0x88 => self.bias = self.bias & 0xff00 | u16::from(value),
            0x89 => self.bias = self.bias & 0x00ff | u16::from(value) << 8,
            reg::FIFO_A..0xa8 => self.fifo[(off >> 2 & 1) as usize].push(value as i8),
            _ => {
                if let Some(r) = gb_register(off) {
                    self.apu.write(r, value);
                }
                if off == reg::CNT_X && value & 0x80 == 0 {
                    self.fifo = [Fifo::default(); 2];
                }
            }
        }
        if matches!(off, reg::CNT_H | 0x83 | reg::CNT_X | reg::BIAS | 0x89) {
            self.mix();
        }
    }

    /// The timer (0 or 1) that empties queue `i`.
    pub fn fifo_timer(&self, i: usize) -> usize {
        usize::from(self.cnt_h >> (10 + 4 * i) & 1)
    }

    /// Whether anybody can hear queue `i`.
    pub fn fifo_on(&self, i: usize) -> bool {
        self.apu.power_on() && self.cnt_h & 0x300 << (4 * i) != 0
    }

    /// Timer `timer` overflowed. Says which queues want 16 bytes more.
    pub fn timer_overflow(&mut self, timer: usize) -> [bool; 2] {
        let mut hungry = [false; 2];
        if !self.apu.power_on() {
            return hungry;
        }
        for i in 0..2 {
            if self.fifo_timer(i) == timer {
                self.fifo[i].pop();
                hungry[i] = self.fifo[i].len <= 16;
            }
        }
        self.mix();
        hungry
    }

    /// Tell the mixer what the queues add, and the channels' share.
    fn mix(&mut self) {
        // At full volume a queue is as loud as the four channels together.
        let level = |i: usize| i32::from(self.fifo[i].held) * if self.cnt_h & 4 << i != 0 { 16 } else { 8 };
        let side = |bit: u32| {
            (0..2).filter(|i| self.cnt_h >> bit >> (4 * i) & 1 != 0).map(|i| level(i as usize)).sum()
        };
        let quieter = [2, 1, 0, 0][usize::from(self.cnt_h & 3)];
        // The converter has ten bits, and the bias says where in them silence is.
        let silence = i32::from(self.bias & 0x3fe);
        let limits = [-silence * 4, (0x3ff - silence) * 4];
        self.apu.set_extra([side(9), side(8)], quieter, limits);
    }

    pub fn set_capture(&mut self, on: bool) {
        self.apu.set_capture(on);
    }

    // ---- save states -----------------------------------------------------

    pub fn save(&self, w: &mut Writer) {
        w.u32(self.rest);
        for f in &self.fifo {
            w.bytes(&f.queue.map(|v| v as u8));
            w.bytes(&[f.start, f.len, f.held as u8]);
        }
        w.u16(self.cnt_h);
        w.u16(self.bias);
        self.apu.save(w);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.rest = r.u32()? & 3;
        for f in &mut self.fifo {
            for (v, &b) in f.queue.iter_mut().zip(r.bytes(32)?) {
                *v = b as i8;
            }
            f.start = r.u8()? & 31;
            f.len = r.u8()?.min(32);
            f.held = r.u8()? as i8;
        }
        self.cnt_h = r.u16()?;
        self.bias = r.u16()?;
        self.apu.load(r)?;
        self.mix();
        self.apu.settle();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK_HZ: u32 = 1 << 24;

    fn write16(s: &mut GbaSound, off: u32, v: u16) {
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            s.write8(off + i as u32, b);
        }
    }

    fn on() -> GbaSound {
        let mut s = GbaSound::new();
        write16(&mut s, reg::CNT_X, 0x80);
        write16(&mut s, 0x80, 0xff77);
        write16(&mut s, reg::CNT_H, 2);
        s
    }

    fn sound(s: &mut GbaSound) -> Vec<i16> {
        let mut out = Vec::new();
        s.apu.drain_into(&mut out);
        out
    }

    #[test]
    fn a_square_plays_its_note() {
        let mut s = on();
        write16(&mut s, 0x62, 0xf080);
        write16(&mut s, 0x64, 0x8000 | 1750); // 440 Hz, as on a Game Boy
        assert_eq!(s.read8(reg::CNT_X), 0x81, "no bits stuck at 1");
        for _ in 0..1 << 14 {
            s.run(CLOCK_HZ >> 14);
        }
        let left: Vec<i16> = sound(&mut s).into_iter().step_by(2).skip(22_050).collect();
        assert_eq!(left.len(), 22_050);
        let up = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((219..=221).contains(&up), "{up}");
    }

    #[test]
    fn the_wave_channel_has_two_banks() {
        let mut s = on();
        s.write8(0x70, 0x00); // bank 0 selected: the CPU reaches bank 1
        s.write8(0x90, 0x12);
        s.write8(0x70, 0x40);
        s.write8(0x90, 0x34);
        assert_eq!(s.read8(0x90), 0x34);
        s.write8(0x70, 0x00);
        assert_eq!(s.read8(0x90), 0x12);
    }

    #[test]
    fn a_queue_empties_by_its_own_timer_and_asks_for_more() {
        let mut s = on();
        write16(&mut s, reg::CNT_H, 0x4000 | 0x3000 | 0x0308); // B on timer 1, both sides
        for i in 0..40u8 {
            s.write8(0xa4 + u32::from(i & 3), i + 1);
        }
        assert_eq!(s.fifo[1].len, 32, "full");
        assert_eq!(s.timer_overflow(0), [true, false], "queue A is empty");
        assert_eq!(s.fifo[1].len, 32);
        for left in (17..32).rev() {
            assert_eq!(s.timer_overflow(1), [false, false], "{left}");
        }
        assert_eq!(s.timer_overflow(1), [false, true]);
        assert_eq!(s.fifo[1].held, 16);
        // Reset empties it at once.
        s.write8(0x83, 0x80);
        assert_eq!((s.fifo[1].len, s.fifo[1].held), (0, 0));
    }

    #[test]
    fn samples_sound_on_their_side() {
        let mut s = on();
        write16(&mut s, reg::CNT_H, 0x0204); // A, full, left, timer 0
        s.run(4000);
        sound(&mut s);
        s.write8(0xa0, 100);
        s.timer_overflow(0);
        s.run(CLOCK_HZ / 1000);
        let out = sound(&mut s);
        let peak = |c: usize| out.iter().skip(c).step_by(2).copied().max().unwrap();
        assert!(peak(0) > 15_000 && peak(1) == 0, "{} {}", peak(0), peak(1));
        s.write8(reg::CNT_X, 0);
        s.run(CLOCK_HZ / 2);
        assert_eq!(*sound(&mut s).last().unwrap(), 0);
    }

    #[test]
    fn the_sum_stays_in_the_converters_ten_bits() {
        // The loudest sample, from one queue or from both on one side.
        let peak = |cnt_h: u16| {
            let mut s = on();
            write16(&mut s, reg::CNT_H, cnt_h);
            s.run(4000);
            sound(&mut s);
            s.write8(0xa0, 127);
            s.write8(0xa4, 127);
            s.timer_overflow(0);
            s.run(CLOCK_HZ / 1000);
            sound(&mut s).into_iter().map(i32::from).max().unwrap()
        };
        let (one, both) = (peak(0x0204), peak(0x220c));
        assert!((one..=one + one / 50).contains(&both), "{one} {both}");
        assert!(both < 32_000, "{both}: room for what the filter adds");
    }
}

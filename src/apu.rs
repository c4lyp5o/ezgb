//! The Game Boy sound chip: two pulse channels (one with sweep), a 4-bit wave
//! channel and a noise channel under a 512 Hz sequencer. The Game Boy Advance
//! has the same four channels, with a second bank of wave RAM.
//!
//! The machine lets time pass with [`Apu::run`], in T-cycles, whenever it needs
//! the chip up to date: before a register access and at the end of a frame.
//! Each channel works out its own steps over that time and gives level changes
//! to a [`Blip`], which makes the 44.1 kHz stereo.

use crate::blip::Blip;
use crate::state::{Reader, Writer};

pub use crate::blip::SAMPLE_RATE;
pub const CLOCK_HZ: u32 = 4_194_304;
/// T-cycles between two sequencer steps (512 Hz).
const SEQUENCER: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Dmg,
    Cgb,
    /// The Game Boy Advance's copy: two wave banks, a 75% wave volume.
    Agb,
}

/// The volume envelope of the pulse and noise channels.
#[derive(Clone, Copy, Debug, Default)]
struct Envelope {
    vol: u8,
    period: u8,
    timer: u8,
    up: bool,
}

impl Envelope {
    fn trigger(&mut self, nrx2: u8) {
        self.vol = nrx2 >> 4;
        self.period = nrx2 & 7;
        self.up = nrx2 & 8 != 0;
        self.timer = if self.period == 0 { 8 } else { self.period };
    }

    fn clock(&mut self) {
        if self.period == 0 {
            return;
        }
        self.timer = self.timer.saturating_sub(1);
        if self.timer == 0 {
            self.timer = self.period;
            if self.up && self.vol < 15 {
                self.vol += 1;
            } else if !self.up && self.vol > 0 {
                self.vol -= 1;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Pulse {
    freq: u16,
    /// T-cycles to the next duty step.
    timer: u32,
    duty: u8,
    pos: u8,
    env: Envelope,
}

const DUTY: [u8; 4] = [0b0000_0001, 0b1000_0001, 0b1000_0111, 0b0111_1110];

impl Pulse {
    fn period(&self) -> u32 {
        (2048 - u32::from(self.freq)) * 4
    }
    fn level(&self) -> i32 {
        i32::from(DUTY[self.duty as usize] >> (7 - self.pos) & 1) * i32::from(self.env.vol)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Sweep {
    period: u8,
    timer: u8,
    shift: u8,
    down: bool,
    shadow: u16,
    enabled: bool,
    /// A calculation went down since the last trigger: turning the direction
    /// round now stops the channel.
    went_down: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Wave {
    freq: u16,
    timer: u32,
    pos: u8,
    /// Two banks of 32 samples; only the Game Boy Advance has the second.
    ram: [u8; 32],
    /// T-cycles since the last sample was fetched (it saturates).
    since: u32,
}

impl Wave {
    fn period(&self) -> u32 {
        (2048 - u32::from(self.freq)) * 2
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Noise {
    timer: u32,
    lfsr: u16,
    env: Envelope,
}

pub struct Apu {
    model: Model,
    /// NR10 ($FF10) to NR52 ($FF26) as written.
    regs: [u8; 0x17],
    /// Which channels play, whether their length counter runs, and how much
    /// of it is left.
    on: [bool; 4],
    length_on: [bool; 4],
    length: [u16; 4],
    ch1: Pulse,
    sweep: Sweep,
    ch2: Pulse,
    ch3: Wave,
    ch4: Noise,
    /// The next sequencer step, and T-cycles until it.
    step: u8,
    step_in: u32,
    /// Make sound (off when nobody listens). The channels run either way.
    pub capture: bool,
    out: Blip,
    /// The level the mixer last gave to `out`: the channels', and what the
    /// Game Boy Advance adds.
    level: [i32; 2],
    extra: [i32; 2],
    /// The lowest and the highest level it can put out.
    limits: [i32; 2],
    /// Right shift of the channels' level (the Game Boy Advance's 25-100%).
    quieter: u32,
}

/// Bits that read as 1, from $FF10.
const READ_MASK: [u8; 0x17] = [
    0x80, 0x3f, 0x00, 0xff, 0xbf, 0xff, 0x3f, 0x00, 0xff, 0xbf, 0x7f, 0xff, 0x9f, 0xff, 0xbf, 0xff,
    0xff, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x70,
];
const NR10: usize = 0x00;
const NR11: usize = 0x01;
const NR12: usize = 0x02;
const NR14: usize = 0x04;
const NR21: usize = 0x06;
const NR22: usize = 0x07;
const NR24: usize = 0x09;
const NR30: usize = 0x0a;
const NR31: usize = 0x0b;
const NR32: usize = 0x0c;
const NR34: usize = 0x0e;
const NR41: usize = 0x10;
const NR42: usize = 0x11;
const NR43: usize = 0x12;
const NR44: usize = 0x13;
const NR50: usize = 0x14;
const NR51: usize = 0x15;
const NR52: usize = 0x16;

impl Apu {
    pub fn new(model: Model) -> Self {
        let mut a = Self {
            model,
            regs: [0; 0x17],
            on: [false; 4],
            length_on: [false; 4],
            length: [0; 4],
            ch1: Pulse::default(),
            sweep: Sweep::default(),
            ch2: Pulse::default(),
            ch3: Wave::default(),
            ch4: Noise::default(),
            step: 0,
            step_in: SEQUENCER,
            capture: true,
            out: Blip::new(CLOCK_HZ),
            level: [0; 2],
            extra: [0; 2],
            limits: [i32::MIN, i32::MAX],
            quieter: 0,
        };
        if model != Model::Agb {
            // What the boot ROM leaves behind.
            a.regs = [
                0x80, 0xbf, 0xf3, 0xff, 0xbf, 0xff, 0x3f, 0x00, 0xff, 0xbf, 0x7f, 0xff, 0x9f, 0xff,
                0xbf, 0xff, 0xff, 0x00, 0x00, 0xbf, 0x77, 0xf3, 0x80,
            ];
            a.on[0] = true;
            a.ch1.duty = 2;
            a.ch1.timer = a.ch1.period();
        }
        a
    }

    pub fn reset(&mut self) {
        let capture = self.capture;
        *self = Self::new(self.model);
        self.capture = capture;
    }

    pub fn power_on(&self) -> bool {
        self.regs[NR52] & 0x80 != 0
    }

    // ---- registers -------------------------------------------------------

    /// Read $FF10-$FF3F.
    pub fn read(&self, addr: u16) -> u8 {
        let a = (addr & 0xff) as usize;
        match a {
            0x26 => {
                let on = (0..4).fold(0, |v, i| v | u8::from(self.on[i]) << i);
                self.regs[NR52] & 0x80 | 0x70 | on
            }
            0x10..=0x25 => self.regs[a - 0x10] | READ_MASK[a - 0x10],
            0x30..=0x3f => match self.wave_byte(a) {
                Some(i) => self.ch3.ram[i],
                None => 0xff,
            },
            _ => 0xff,
        }
    }

    /// [`Self::read`] as the Game Boy Advance has it: what cannot be read is 0.
    pub fn read_plain(&self, addr: u16) -> u8 {
        let a = (addr & 0xff) as usize;
        match a {
            0x26 => self.read(addr) & 0x8f,
            0x10..=0x25 => self.regs[a - 0x10] & !READ_MASK[a - 0x10],
            _ => self.read(addr),
        }
    }

    /// The byte of wave RAM the CPU reaches at `a`. While the channel plays
    /// that is the byte being played, and on a Game Boy only in the moment it
    /// is fetched. The Game Boy Advance gives the bank that is not selected.
    fn wave_byte(&self, a: usize) -> Option<usize> {
        let i = a & 0xf;
        match self.model {
            Model::Agb => Some(i + if self.regs[NR30] & 0x40 != 0 { 0 } else { 16 }),
            _ if !self.on[2] => Some(i),
            Model::Dmg if self.ch3.since >= 2 => None,
            _ => Some(self.ch3.pos as usize / 2),
        }
    }

    /// Write $FF10-$FF3F.
    pub fn write(&mut self, addr: u16, value: u8) {
        let a = (addr & 0xff) as usize;
        if (0x30..=0x3f).contains(&a) {
            if let Some(i) = self.wave_byte(a) {
                self.ch3.ram[i] = value;
            }
            self.mix();
            return;
        }
        if !(0x10..=0x26).contains(&a) {
            return;
        }
        let r = a - 0x10;
        if r == NR52 {
            let (was, now) = (self.power_on(), value & 0x80 != 0);
            if was && !now {
                self.power_off();
            } else if !was && now {
                self.step = 0;
            }
            self.regs[NR52] = value & 0x80;
            self.mix();
            return;
        }
        if !self.power_on() {
            // Only a monochrome Game Boy's length counters still listen.
            if self.model == Model::Dmg {
                self.load_length(r, value);
            }
            return;
        }
        self.regs[r] = value;
        self.load_length(r, value);
        match r {
            NR10 => {
                let down = value & 8 != 0;
                if self.sweep.went_down && !down {
                    self.on[0] = false;
                }
                self.sweep.period = value >> 4 & 7;
                self.sweep.down = down;
                self.sweep.shift = value & 7;
            }
            NR11 => self.ch1.duty = value >> 6,
            NR21 => self.ch2.duty = value >> 6,
            // Volume and envelope 0: the channel's converter is off.
            NR12 => self.on[0] &= value & 0xf8 != 0,
            NR22 => self.on[1] &= value & 0xf8 != 0,
            NR42 => self.on[3] &= value & 0xf8 != 0,
            NR30 => self.on[2] &= value & 0x80 != 0,
            0x03 => self.ch1.freq = self.ch1.freq & 0x700 | u16::from(value),
            0x08 => self.ch2.freq = self.ch2.freq & 0x700 | u16::from(value),
            0x0d => self.ch3.freq = self.ch3.freq & 0x700 | u16::from(value),
            NR14 => {
                self.ch1.freq = self.ch1.freq & 0xff | u16::from(value & 7) << 8;
                self.start(0, value);
            }
            NR24 => {
                self.ch2.freq = self.ch2.freq & 0xff | u16::from(value & 7) << 8;
                self.start(1, value);
            }
            NR34 => {
                self.ch3.freq = self.ch3.freq & 0xff | u16::from(value & 7) << 8;
                self.start(2, value);
            }
            NR44 => self.start(3, value),
            _ => {}
        }
        self.mix();
    }

    /// The length half of NRx1.
    fn load_length(&mut self, r: usize, value: u8) {
        match r {
            NR11 => self.length[0] = 64 - u16::from(value & 0x3f),
            NR21 => self.length[1] = 64 - u16::from(value & 0x3f),
            NR31 => self.length[2] = 256 - u16::from(value),
            NR41 => self.length[3] = 64 - u16::from(value & 0x3f),
            _ => {}
        }
    }

    /// NRx4: the length switch (bit 6) and the trigger (bit 7).
    fn start(&mut self, ch: usize, value: u8) {
        let (was, now, trigger) = (self.length_on[ch], value & 0x40 != 0, value & 0x80 != 0);
        self.length_on[ch] = now;
        // Switched on in the half where the next step leaves lengths alone,
        // the counter takes that clock at once.
        let half = self.step & 1 != 0;
        if !was && now && half && self.length[ch] > 0 {
            self.length[ch] -= 1;
            if self.length[ch] == 0 && !trigger {
                self.on[ch] = false;
            }
        }
        if !trigger {
            return;
        }
        if self.length[ch] == 0 {
            let full = if ch == 2 { 256 } else { 64 };
            self.length[ch] = full - u16::from(now && half);
        }
        match ch {
            0 => {
                self.on[0] = self.regs[NR12] & 0xf8 != 0;
                self.ch1.timer = self.ch1.period();
                self.ch1.env.trigger(self.regs[NR12]);
                let s = &mut self.sweep;
                s.shadow = self.ch1.freq;
                s.timer = if s.period == 0 { 8 } else { s.period };
                s.enabled = s.period != 0 || s.shift != 0;
                s.went_down = false;
                if s.shift != 0 {
                    self.sweep_next();
                }
            }
            1 => {
                self.on[1] = self.regs[NR22] & 0xf8 != 0;
                self.ch2.timer = self.ch2.period();
                self.ch2.env.trigger(self.regs[NR22]);
            }
            2 => {
                if self.model == Model::Dmg && self.on[2] && self.ch3.timer <= 2 {
                    self.garble_wave();
                }
                self.on[2] = self.regs[NR30] & 0x80 != 0;
                self.ch3.pos = 0;
                self.ch3.timer = self.ch3.period() + 6;
                self.ch3.since = 2;
            }
            _ => {
                self.on[3] = self.regs[NR42] & 0xf8 != 0;
                self.ch4.timer = self.noise_period();
                self.ch4.lfsr = 0x7fff;
                self.ch4.env.trigger(self.regs[NR42]);
            }
        }
    }

    /// Starting the wave channel again just as it fetches a sample writes that
    /// part of a monochrome Game Boy's wave RAM over its start.
    fn garble_wave(&mut self) {
        let at = usize::from((self.ch3.pos + 1) & 31) / 2;
        if at < 4 {
            self.ch3.ram[0] = self.ch3.ram[at];
        } else {
            self.ch3.ram.copy_within(at & !3..(at & !3) + 4, 0);
        }
    }

    /// NR52 bit 7 cleared: the registers and channels go, wave RAM and a
    /// monochrome Game Boy's length counters stay.
    fn power_off(&mut self) {
        self.regs = [0; 0x17];
        self.on = [false; 4];
        self.length_on = [false; 4];
        if self.model != Model::Dmg {
            self.length = [0; 4];
        }
        self.ch1 = Pulse::default();
        self.ch2 = Pulse::default();
        self.sweep = Sweep::default();
        self.ch3 = Wave { ram: self.ch3.ram, ..Wave::default() };
        self.ch4 = Noise::default();
    }

    /// DIV was written. The sequencer counts on it, so a step may come early.
    pub fn div_reset(&mut self) {
        if self.step_in <= SEQUENCER / 2 {
            self.sequence();
        }
        self.step_in = SEQUENCER;
    }

    // ---- time ------------------------------------------------------------

    /// Let `t` T-cycles pass.
    pub fn run(&mut self, mut t: u32) {
        while t > 0 {
            let now = t.min(self.step_in);
            if self.power_on() {
                self.run_pulse(0, now);
                self.run_pulse(1, now);
                self.run_wave(now);
                self.run_noise(now);
            }
            if self.capture {
                self.out.advance(now);
            } else {
                self.out.skip(now);
            }
            t -= now;
            self.step_in -= now;
            if self.step_in == 0 {
                self.step_in = SEQUENCER;
                self.sequence();
            }
        }
    }

    fn run_pulse(&mut self, ch: usize, t: u32) {
        if !self.on[ch] {
            return;
        }
        let gain = self.gain(ch);
        let c = if ch == 0 { &mut self.ch1 } else { &mut self.ch2 };
        if c.timer > t {
            c.timer -= t;
            return;
        }
        let period = c.period();
        if !self.capture || c.env.vol == 0 || gain == [0, 0] {
            let steps = (t - c.timer) / period + 1;
            c.timer = c.timer + steps * period - t;
            c.pos = (u32::from(c.pos) + steps) as u8 & 7;
            return;
        }
        let mut at = c.timer;
        let mut level = c.level();
        while at <= t {
            c.pos = (c.pos + 1) & 7;
            let new = c.level();
            if new != level {
                let by = [(new - level) * gain[0], (new - level) * gain[1]];
                self.out.add(at, by);
                self.level[0] += by[0];
                self.level[1] += by[1];
                level = new;
            }
            at += period;
        }
        c.timer = at - t;
    }

    fn run_wave(&mut self, t: u32) {
        if !self.on[2] {
            return;
        }
        if self.ch3.timer > t {
            self.ch3.timer -= t;
            self.ch3.since = self.ch3.since.saturating_add(t);
            return;
        }
        let period = self.ch3.period();
        let last = if self.wave_banks() { 63 } else { 31 };
        let gain = self.gain(2);
        if !self.capture || gain == [0, 0] {
            let steps = (t - self.ch3.timer) / period + 1;
            self.ch3.timer = self.ch3.timer + steps * period - t;
            self.ch3.pos = (u32::from(self.ch3.pos) + steps) as u8 & last;
        } else {
            let mut at = self.ch3.timer;
            let mut level = self.wave_level();
            while at <= t {
                self.ch3.pos = (self.ch3.pos + 1) & last;
                let new = self.wave_level();
                if new != level {
                    let by = [(new - level) * gain[0], (new - level) * gain[1]];
                    self.out.add(at, by);
                    self.level[0] += by[0];
                    self.level[1] += by[1];
                    level = new;
                }
                at += period;
            }
            self.ch3.timer = at - t;
        }
        self.ch3.since = period - self.ch3.timer;
    }

    fn run_noise(&mut self, t: u32) {
        if !self.on[3] {
            return;
        }
        if self.ch4.timer > t {
            self.ch4.timer -= t;
            return;
        }
        let period = self.noise_period();
        let gain = self.gain(3);
        let vol = i32::from(self.ch4.env.vol);
        let heard = self.capture && vol != 0 && gain != [0, 0];
        let short = self.regs[NR43] & 8 != 0;
        let mut at = self.ch4.timer;
        while at <= t {
            let old = self.ch4.lfsr;
            let bit = (old ^ old >> 1) & 1;
            let mut new = old >> 1 | bit << 14;
            if short {
                new = new & !0x40 | bit << 6;
            }
            self.ch4.lfsr = new;
            if heard && (old ^ new) & 1 != 0 {
                let by = if new & 1 == 0 { vol } else { -vol };
                let by = [by * gain[0], by * gain[1]];
                self.out.add(at, by);
                self.level[0] += by[0];
                self.level[1] += by[1];
            }
            at += period;
        }
        self.ch4.timer = at - t;
    }

    fn noise_period(&self) -> u32 {
        let nr43 = self.regs[NR43];
        let base = match nr43 & 7 {
            0 => 8,
            n => u32::from(n) * 16,
        };
        // Shifts 14 and 15 never clock the register; that far off is never.
        base << (nr43 >> 4)
    }

    /// One 512 Hz step: lengths on every other one, sweep on 2 and 6,
    /// envelopes on 7.
    fn sequence(&mut self) {
        let step = self.step;
        self.step = (step + 1) & 7;
        if step & 1 == 0 {
            for ch in 0..4 {
                if self.length_on[ch] && self.length[ch] > 0 {
                    self.length[ch] -= 1;
                    if self.length[ch] == 0 {
                        self.on[ch] = false;
                    }
                }
            }
        }
        if step & 3 == 2 {
            self.clock_sweep();
        }
        if step == 7 {
            self.ch1.env.clock();
            self.ch2.env.clock();
            self.ch4.env.clock();
        }
        self.mix();
    }

    fn clock_sweep(&mut self) {
        self.sweep.timer = self.sweep.timer.saturating_sub(1);
        if self.sweep.timer > 0 {
            return;
        }
        self.sweep.timer = if self.sweep.period == 0 { 8 } else { self.sweep.period };
        if !self.sweep.enabled || self.sweep.period == 0 {
            return;
        }
        let next = self.sweep_next();
        if next <= 2047 && self.sweep.shift != 0 {
            self.sweep.shadow = next;
            self.ch1.freq = next;
            self.sweep_next();
        }
    }

    /// The pitch the sweep would go to; past the top the channel stops.
    fn sweep_next(&mut self) -> u16 {
        let s = &mut self.sweep;
        let by = s.shadow >> s.shift;
        let next = if s.down {
            s.went_down = true;
            s.shadow - by
        } else {
            s.shadow + by
        };
        if next > 2047 {
            self.on[0] = false;
        }
        next
    }

    // ---- mixing ----------------------------------------------------------

    fn wave_banks(&self) -> bool {
        self.model == Model::Agb && self.regs[NR30] & 0x20 != 0
    }

    fn wave_level(&self) -> i32 {
        let pos = self.ch3.pos as usize;
        let second = self.model == Model::Agb && (self.regs[NR30] & 0x40 != 0) != (pos >= 32);
        let byte = self.ch3.ram[(pos & 31) / 2 + usize::from(second) * 16];
        let v = i32::from(if pos & 1 == 0 { byte >> 4 } else { byte & 15 });
        if self.model == Model::Agb && self.regs[NR32] & 0x80 != 0 {
            return v * 3 / 4;
        }
        match self.regs[NR32] >> 5 & 3 {
            0 => 0,
            n => v >> (n - 1),
        }
    }

    /// What one step of channel `ch` is worth on the left and the right.
    fn gain(&self, ch: usize) -> [i32; 2] {
        let (vol, pan) = (self.regs[NR50], self.regs[NR51] >> ch);
        let side = |on: u8, vol: u8| if on != 0 { ((i32::from(vol & 7) + 1) * 4) >> self.quieter } else { 0 };
        [side(pan & 0x10, vol >> 4), side(pan & 1, vol)]
    }

    /// Give `out` the level as it is now, after something else than time
    /// changed it.
    fn mix(&mut self) {
        let levels = [
            if self.on[0] { self.ch1.level() } else { 0 },
            if self.on[1] { self.ch2.level() } else { 0 },
            if self.on[2] { self.wave_level() } else { 0 },
            if self.on[3] && self.ch4.lfsr & 1 == 0 { i32::from(self.ch4.env.vol) } else { 0 },
        ];
        let mut now = self.extra;
        for (ch, level) in levels.into_iter().enumerate() {
            let gain = self.gain(ch);
            now[0] += level * gain[0];
            now[1] += level * gain[1];
        }
        let now = now.map(|v| v.clamp(self.limits[0], self.limits[1]));
        if now != self.level {
            if self.capture {
                self.out.add(0, [now[0] - self.level[0], now[1] - self.level[1]]);
            }
            self.level = now;
        }
    }

    /// The Game Boy Advance's own sound on top, and how much quieter (a right
    /// shift) the four channels are beside it. The sum stays in `limits`.
    pub fn set_extra(&mut self, extra: [i32; 2], quieter: u32, limits: [i32; 2]) {
        (self.extra, self.quieter, self.limits) = (extra, quieter, limits);
        self.mix();
    }

    /// Append the sound made so far to `out`, left and right in turn.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        self.out.drain_into(out);
    }

    /// Turn sound on or off. Off, a game runs faster.
    pub fn set_capture(&mut self, on: bool) {
        if on != self.capture {
            self.capture = on;
            self.settle();
        }
    }

    /// Hold the present level without a click: after a loaded state, or when
    /// sound comes back on.
    pub fn settle(&mut self) {
        self.mix();
        self.out.settle(self.level);
    }

    // ---- save states -----------------------------------------------------

    pub fn save(&self, w: &mut Writer) {
        w.bytes(&self.regs);
        for ch in 0..4 {
            w.bool(self.on[ch]);
            w.bool(self.length_on[ch]);
            w.u16(self.length[ch]);
        }
        let env = |w: &mut Writer, e: &Envelope| {
            w.bytes(&[e.vol, e.period, e.timer, u8::from(e.up)]);
        };
        for c in [&self.ch1, &self.ch2] {
            w.u16(c.freq);
            w.u32(c.timer);
            w.bytes(&[c.duty, c.pos]);
            env(w, &c.env);
        }
        let s = &self.sweep;
        w.bytes(&[s.period, s.timer, s.shift]);
        w.u16(s.shadow);
        w.bool(s.down);
        w.bool(s.enabled);
        w.bool(s.went_down);
        w.u16(self.ch3.freq);
        w.u32(self.ch3.timer);
        w.u8(self.ch3.pos);
        w.u32(self.ch3.since);
        w.bytes(&self.ch3.ram);
        w.u32(self.ch4.timer);
        w.u16(self.ch4.lfsr);
        env(w, &self.ch4.env);
        w.u8(self.step);
        w.u32(self.step_in);
        w.u32(self.out.phase());
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.regs.copy_from_slice(r.bytes(0x17)?);
        for ch in 0..4 {
            self.on[ch] = r.bool()?;
            self.length_on[ch] = r.bool()?;
            self.length[ch] = r.u16()?.min(256);
        }
        let env = |r: &mut Reader| -> Result<Envelope, String> {
            Ok(Envelope { vol: r.u8()? & 15, period: r.u8()? & 7, timer: r.u8()?, up: r.bool()? })
        };
        // A channel that is on has a step to come.
        let on = self.on.map(u32::from);
        for (c, on) in [&mut self.ch1, &mut self.ch2].into_iter().zip(on) {
            c.freq = r.u16()? & 0x7ff;
            c.timer = r.u32()?.clamp(on, 8192);
            c.duty = r.u8()? & 3;
            c.pos = r.u8()? & 7;
            c.env = env(r)?;
        }
        let s = &mut self.sweep;
        (s.period, s.timer, s.shift) = (r.u8()? & 7, r.u8()?, r.u8()? & 7);
        s.shadow = r.u16()? & 0x7ff;
        (s.down, s.enabled, s.went_down) = (r.bool()?, r.bool()?, r.bool()?);
        self.ch3.freq = r.u16()? & 0x7ff;
        self.ch3.timer = r.u32()?.clamp(on[2], 8192);
        self.ch3.pos = r.u8()? & if self.model == Model::Agb { 63 } else { 31 };
        self.ch3.since = r.u32()?;
        self.ch3.ram.copy_from_slice(r.bytes(32)?);
        self.ch4.timer = r.u32()?.max(on[3]);
        self.ch4.lfsr = r.u16()?;
        self.ch4.env = env(r)?;
        self.step = r.u8()? & 7;
        self.step_in = r.u32()?.clamp(1, SEQUENCER);
        let phase = r.u32()?;
        self.settle();
        self.out.set_phase(phase);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(freq: u16) -> Apu {
        let mut a = Apu::new(Model::Dmg);
        a.write(0xff26, 0);
        a.write(0xff26, 0x80);
        a.write(0xff24, 0x77);
        a.write(0xff25, 0xff);
        a.write(0xff11, 0x80); // 50%
        a.write(0xff12, 0xf0); // full volume, no envelope
        a.write(0xff13, freq as u8);
        a.write(0xff14, 0x80 | (freq >> 8) as u8);
        a
    }

    fn sound(a: &mut Apu) -> Vec<i16> {
        let mut out = Vec::new();
        a.drain_into(&mut out);
        out
    }

    /// Rising edges a second in the left channel, once it has settled.
    fn pitch(samples: &[i16]) -> usize {
        let left: Vec<i16> = samples.iter().step_by(2).skip(22_050).copied().collect();
        left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count() * 2
    }

    #[test]
    fn a_pulse_plays_its_note() {
        // 131072 / (2048 - 1750) = 440 Hz.
        let mut a = playing(1750);
        a.run(CLOCK_HZ);
        let s = sound(&mut a);
        assert_eq!(s.len(), 2 * SAMPLE_RATE as usize);
        assert!((438..=441).contains(&pitch(&s)), "{}", pitch(&s));
    }

    #[test]
    fn nr13_alone_changes_the_note() {
        // Vibrato writes only the low byte.
        let mut a = playing(1750);
        a.write(0xff13, 0x00); // 1536: 256 Hz
        a.run(CLOCK_HZ);
        let p = pitch(&sound(&mut a));
        assert!((254..=257).contains(&p), "{p}");
    }

    #[test]
    fn volume_0_is_silent_and_panning_picks_a_side() {
        let mut a = playing(1750);
        a.write(0xff25, 0x10); // left only
        a.run(CLOCK_HZ / 4);
        let s = sound(&mut a);
        let peak = |c: usize| s.iter().skip(8000 + c).step_by(2).map(|v| v.abs()).max().unwrap();
        assert!(peak(0) > 2000, "{}", peak(0));
        assert!(peak(1) < 40, "{}", peak(1));
        a.write(0xff12, 0x08); // volume 0, converter on
        a.write(0xff14, 0x86);
        a.run(CLOCK_HZ);
        assert!(sound(&mut a).iter().skip(60_000).all(|v| v.abs() < 4));
    }

    #[test]
    fn noise_steps_at_its_own_rate() {
        let mut a = playing(0);
        a.write(0xff21, 0xf0);
        a.write(0xff22, 0x00); // every 8 T-cycles
        a.write(0xff23, 0x80);
        let (mut lfsr, mut steps) = (0x7fffu16, 0);
        a.run(8 * 1000);
        while lfsr != a.ch4.lfsr && steps < 5000 {
            let bit = (lfsr ^ lfsr >> 1) & 1;
            lfsr = lfsr >> 1 | bit << 14;
            steps += 1;
        }
        assert_eq!(steps, 1000);
    }

    #[test]
    fn time_in_one_go_or_in_steps_is_the_same() {
        let make = |parts: &[u32]| {
            let mut a = playing(1900);
            for (addr, v) in [(0xff10, 0x15), (0xff30, 0x5a), (0xff1a, 0x80), (0xff1c, 0x20)] {
                a.write(addr, v);
            }
            for (addr, v) in [(0xff1d, 0x80), (0xff1e, 0x86), (0xff21, 0xa3), (0xff22, 0x32), (0xff23, 0x80)] {
                a.write(addr, v);
            }
            let mut left = 400_000;
            for t in parts.iter().cycle() {
                let t = left.min(*t);
                a.run(t);
                left -= t;
                if left == 0 {
                    break;
                }
            }
            let mut w = Writer::new();
            a.save(&mut w);
            (w.bytes, sound(&mut a))
        };
        assert_eq!(make(&[4]), make(&[400_000]));
        assert_eq!(make(&[4]), make(&[12, 700, 4, 90_000]));
    }

    #[test]
    fn silence_does_not_change_the_state() {
        let run = |capture| {
            let mut a = playing(1900);
            a.set_capture(capture);
            a.write(0xff21, 0xa3);
            a.write(0xff23, 0x80);
            a.run(1_000_000);
            let mut w = Writer::new();
            a.save(&mut w);
            w.bytes
        };
        assert!(run(true) == run(false));
    }

    #[test]
    fn a_state_loads_back_the_same() {
        let mut a = playing(1900);
        a.run(123_456);
        let mut w = Writer::new();
        a.save(&mut w);
        let mut b = Apu::new(Model::Dmg);
        b.load(&mut Reader::new(&w.bytes)).unwrap();
        let mut again = Writer::new();
        b.save(&mut again);
        assert_eq!(w.bytes, again.bytes);
    }

    #[test]
    fn nr33_waits_for_the_next_sample() {
        let mut a = Apu::new(Model::Cgb);
        a.write(0xff1a, 0x80);
        a.write(0xff1d, 0x00);
        a.write(0xff1e, 0x87); // $700: 512 T-cycles a sample
        a.write(0xff1d, 0xf0); // $7F0: 32
        a.run(512 + 6);
        assert_eq!(a.ch3.pos, 1);
        a.run(64);
        assert_eq!(a.ch3.pos, 3);
    }
}

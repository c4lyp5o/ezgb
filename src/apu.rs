//! The Game Boy sound chip: two pulse channels (one with sweep), a 4-bit
//! wave channel and a noise channel, a 512 Hz frame sequencer, and mixing at
//! 44.1 kHz.
//!
//! The machine calls [`Apu::clock`] with T-cycles. Timers are kept in Q16
//! T-cycles and samples are emitted at exactly 44,100 Hz through a Q16
//! accumulator, so audio never drifts against the video clock.

use crate::state::{Reader, Writer};

pub const SAMPLE_RATE: u32 = 44_100;
const CLOCK_HZ: u64 = 4_194_304;
/// T-cycles per sample in Q16.
const SAMPLE_PERIOD_Q16: u64 = (CLOCK_HZ << 16) / SAMPLE_RATE as u64;
/// Frame sequencer step: 512 Hz = 4,194,304 / 512 = 8,192 T-cycles, in Q16.
const FS_PERIOD_Q16: u64 = 8_192 << 16;

#[derive(Clone, Copy, Debug, Default)]
struct Pulse {
    enabled: bool,
    dac: bool,
    length: u16,
    freq: u16,
    timer: u64,
    duty_pos: u8,
    duty: u8,
    /// Volume envelope.
    vol: u8,
    env_period: u8,
    env_timer: u8,
    env_up: bool,
    /// Sweep (channel 1 only).
    sweep_period: u8,
    sweep_timer: u8,
    sweep_shift: u8,
    sweep_down: bool,
    sweep_shadow: u16,
    sweep_enabled: bool,
    /// Set once a sweep calculation has used subtract mode since the last
    /// trigger: clearing sweep_down afterwards disables the channel.
    sweep_neg_used: bool,
    /// High-pass "zombie" is not modelled.
    length_on: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Wave {
    enabled: bool,
    dac: bool,
    length: u16,
    freq: u16,
    timer: u64,
    pos: u8,
    vol_code: u8,
    length_on: bool,
    ram: [u8; 16],
    /// True while a sample is being fetched (the ROMs check that writes to
    /// the wave RAM while playing are lost / hit the current byte).
    playing: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Noise {
    enabled: bool,
    dac: bool,
    length: u16,
    timer: u64,
    shift: u8,
    div: u8,
    width: bool,
    lfsr: u16,
    vol: u8,
    env_period: u8,
    env_timer: u8,
    env_up: bool,
    length_on: bool,
}

pub struct Apu {
    /// True in CGB mode: the wave channel's RAM reads behave differently
    /// while the channel is active.
    cgb: bool,
    // Registers, with write-only bits that read back 1.
    nr10: u8,
    nr11: u8,
    nr12: u8,
    nr13: u8,
    nr14: u8,
    nr21: u8,
    nr22: u8,
    nr23: u8,
    nr24: u8,
    nr30: u8,
    nr31: u8,
    nr32: u8,
    nr33: u8,
    nr34: u8,
    nr41: u8,
    nr42: u8,
    nr43: u8,
    nr44: u8,
    nr50: u8,
    nr51: u8,
    nr52: u8,
    wave: [u8; 16],
    wave_pos: u8,
    ch1: Pulse,
    ch2: Pulse,
    ch3: Wave,
    ch4: Noise,
    fs_step: u8,
    fs_timer: u64,
    samp_acc: u64,
    /// Samples produced since the last drain.
    pub samples: Vec<i16>,
    /// Capture samples into `samples` (off when nobody asked for audio).
    pub capture: bool,
    /// DC-avoiding output filter state.
    hp: f32,
}

impl Default for Apu {
    fn default() -> Self {
        Self::with_mode(false)
    }
}

impl Apu {
    pub fn new() -> Self {
        Self::with_mode(false)
    }

    pub fn with_mode(cgb: bool) -> Self {
        Self {
            cgb,
            nr10: 0x80,
            nr11: 0x3f,
            nr12: 0,
            nr13: 0xff,
            nr14: 0xbf,
            nr21: 0x3f,
            nr22: 0,
            nr23: 0xff,
            nr24: 0xbf,
            nr30: 0x7f,
            nr31: 0xff,
            nr32: 0,
            nr33: 0xff,
            nr34: 0xbf,
            nr41: 0xff,
            nr42: 0,
            nr43: 0,
            nr44: 0xbf,
            nr50: 0x77,
            nr51: 0xf3,
            nr52: 0xf1,
            wave: [0; 16],
            wave_pos: 0,
            ch1: Pulse::default(),
            ch2: Pulse::default(),
            ch3: Wave::default(),
            ch4: Noise::default(),
            fs_step: 0,
            fs_timer: FS_PERIOD_Q16,
            samp_acc: SAMPLE_PERIOD_Q16,
            samples: Vec::new(),
            capture: true,
            hp: 0.0,
        }
    }

    pub fn reset(&mut self) {
        let capture = self.capture;
        *self = Self::with_mode(self.cgb);
        self.capture = capture;
    }

    /// Power the chip down (NR52 bit 7 cleared): registers and channels are
    /// cleared to zero, wave RAM and the frame sequencer keep running.
    fn power_off(&mut self) {
        let samples = std::mem::take(&mut self.samples);
        let wave = self.wave;
        let fs_step = self.fs_step;
        let fs_timer = self.fs_timer;
        let samp_acc = self.samp_acc;
        let hp = self.hp;
        // DMG keeps channel lengths across power-off; CGB clears them. The
        // power_off caller has just reset everything above with the re-init,
        // so restore the surviving lengths.
        let ch1_len = self.ch1.length;
        let ch2_len = self.ch2.length;
        let ch3_len = self.ch3.length;
        let ch4_len = self.ch4.length;
        *self = Self::with_mode(self.cgb);
        if !self.cgb {
            self.ch1.length = ch1_len;
            self.ch2.length = ch2_len;
            self.ch3.length = ch3_len;
            self.ch4.length = ch4_len;
        }
        self.samples = samples;
        self.wave = wave;
        self.fs_step = fs_step;
        self.fs_timer = fs_timer;
        self.samp_acc = samp_acc;
        self.hp = hp;
        self.ch3.ram = wave;
        self.nr10 = 0;
        self.nr11 = 0;
        self.nr12 = 0;
        self.nr13 = 0;
        self.nr14 = 0;
        self.nr21 = 0;
        self.nr22 = 0;
        self.nr23 = 0;
        self.nr24 = 0;
        self.nr30 = 0;
        self.nr31 = 0;
        self.nr32 = 0;
        self.nr33 = 0;
        self.nr34 = 0;
        self.nr41 = 0;
        self.nr42 = 0;
        self.nr43 = 0;
        self.nr44 = 0;
        self.nr50 = 0;
        self.nr51 = 0;
        self.nr52 = 0;
    }

    pub fn power_on(&self) -> bool {
        self.nr52 & 0x80 != 0
    }

    pub fn read(&self, addr: u16) -> u8 {
        let a = (addr & 0xff) as usize;
        match a {
            0x10 => self.nr10 | 0x80,
            0x11 => self.nr11 | 0x3f,
            0x12 => self.nr12,
            0x13 => 0xff,
            0x14 => self.nr14 | 0xbf,
            0x16 => self.nr21 | 0x3f,
            0x17 => self.nr22,
            0x18 => 0xff,
            0x19 => self.nr24 | 0xbf,
            0x1a => self.nr30 | 0x7f,
            0x1b => 0xff,
            0x1c => self.nr32 | 0x9f,
            0x1d => 0xff,
            0x1e => self.nr34 | 0xbf,
            0x20 => 0xff,
            0x21 => self.nr42,
            0x22 => self.nr43,
            0x23 => self.nr44 | 0xbf,
            0x24 => self.nr50,
            0x25 => self.nr51,
            0x26 => (self.nr52 & 0x80) | 0x70
                | (self.ch1.enabled as u8)
                | ((self.ch2.enabled as u8) << 1)
                | ((self.ch3.enabled as u8) << 2)
                | ((self.ch4.enabled as u8) << 3),
            0x30..=0x3f => {
                let i = (a - 0x30) & 0xf;
                if self.ch3.enabled && self.ch3.dac {
                    // While the wave channel plays, every wave RAM address is
                    // the byte the channel is reading. On the DMG the access
                    // only works within a couple of clocks of a fetch; at any
                    // other time reads return $FF.
                    if self.cgb || self.wave_fetch_soon() {
                        self.wave[(self.ch3.pos >> 1) as usize & 0xf]
                    } else {
                        0xff
                    }
                } else {
                    self.wave[i]
                }
            }
            _ => 0xff,
        }
    }

    pub fn write(&mut self, addr: u16, value: u8) {
        let a = (addr & 0xff) as usize;
        if !self.power_on() && a != 0x26 {
            // While powered off, writes to the channel registers are ignored,
            // except NR41 (length load), which stays writable on DMG only, and
            // wave RAM which is always writable.
            if a < 0x30 && !(a == 0x20 && !self.cgb) {
                return;
            }
        }
        match a {
            0x10 => {
                self.nr10 = value;
                let pace = (value >> 4) & 7;
                let down = value & 0x08 != 0;
                // Clearing the direction bit after a subtract calculation
                // since the last trigger disables the channel at once.
                if self.ch1.sweep_neg_used && self.ch1.sweep_down && !down {
                    self.ch1.enabled = false;
                }
                self.ch1.sweep_period = pace;
                self.ch1.sweep_down = down;
                self.ch1.sweep_shift = value & 7;
                if pace == 0 {
                    self.ch1.sweep_enabled = false;
                }
            }
            0x11 => {
                self.nr11 = value;
                self.ch1.duty = value >> 6;
                self.ch1.length = 64 - (value & 0x3f) as u16;
            }
            0x12 => {
                self.nr12 = value;
                self.ch1.dac = value & 0xf8 != 0;
                if !self.ch1.dac {
                    self.ch1.enabled = false;
                }
            }
            0x13 => self.nr13 = value,
            0x14 => {
                self.nr14 = value;
                self.ch1.freq = ((value as u16 & 7) << 8) | self.nr13 as u16;
                let was_on = self.ch1.length_on;
                self.ch1.length_on = value & 0x40 != 0;
                let trigger = value & 0x80 != 0;
                self.extra_length_clock(0, was_on, self.ch1.length_on, trigger);
                if value & 0x80 != 0 {
                    self.trigger_pulse1();
                }
            }
            0x16 => {
                self.nr21 = value;
                self.ch2.duty = value >> 6;
                self.ch2.length = 64 - (value & 0x3f) as u16;
            }
            0x17 => {
                self.nr22 = value;
                self.ch2.dac = value & 0xf8 != 0;
                if !self.ch2.dac {
                    self.ch2.enabled = false;
                }
            }
            0x18 => self.nr23 = value,
            0x19 => {
                self.nr24 = value;
                self.ch2.freq = ((value as u16 & 7) << 8) | self.nr23 as u16;
                let was_on = self.ch2.length_on;
                self.ch2.length_on = value & 0x40 != 0;
                let trigger = value & 0x80 != 0;
                self.extra_length_clock(1, was_on, self.ch2.length_on, trigger);
                if value & 0x80 != 0 {
                    self.trigger_pulse2();
                }
            }
            0x1a => {
                self.nr30 = value;
                self.ch3.dac = value & 0x80 != 0;
                if !self.ch3.dac {
                    self.ch3.enabled = false;
                }
            }
            0x1b => {
                // NR31: length load (write-only, reads 0xFF).
                self.nr31 = value;
                self.ch3.length = 256 - value as u16;
            }
            0x1c => {
                // NR32: output level.
                self.nr32 = value;
                self.ch3.vol_code = (value >> 5) & 3;
            }
            0x1d => {
                // NR33 low frequency byte: the reload period follows at once,
                // but the countdown in flight is not reloaded.
                self.nr33 = value;
                self.ch3.freq = (self.ch3.freq & 0x700) | value as u16;
            }
            0x1e => {
                self.nr34 = value;
                self.ch3.freq = ((value as u16 & 7) << 8) | self.nr33 as u16;
                let was_on = self.ch3.length_on;
                self.ch3.length_on = value & 0x40 != 0;
                let trigger = value & 0x80 != 0;
                self.extra_length_clock(2, was_on, self.ch3.length_on, trigger);
                if value & 0x80 != 0 {
                    self.trigger_wave();
                }
            }
            0x20 => {
                self.nr41 = value;
                self.ch4.length = 64 - (value & 0x3f) as u16;
            }
            0x21 => {
                self.nr42 = value;
                self.ch4.dac = value & 0xf8 != 0;
                if !self.ch4.dac {
                    self.ch4.enabled = false;
                }
            }
            0x22 => {
                self.nr43 = value;
                self.ch4.shift = value >> 4;
                self.ch4.width = value & 0x08 != 0;
                self.ch4.div = value & 7;
            }
            0x23 => {
                self.nr44 = value;
                let was_on = self.ch4.length_on;
                self.ch4.length_on = value & 0x40 != 0;
                let trigger = value & 0x80 != 0;
                self.extra_length_clock(3, was_on, self.ch4.length_on, trigger);
                if value & 0x80 != 0 {
                    self.trigger_noise();
                }
            }
            0x24 => self.nr50 = value,
            0x25 => self.nr51 = value,
            0x26 => {
                let was_on = self.power_on();
                if was_on && value & 0x80 == 0 {
                    self.power_off();
                } else {
                    self.nr52 = value & 0x80;
                }
            }
            0x30..=0x3f => {
                let i = (a - 0x30) & 0xf;
                if self.ch3.enabled && self.ch3.dac {
                    // While playing, writes hit the byte being read (DMG only
                    // within a couple of clocks of the fetch).
                    if self.cgb || self.wave_fetch_soon() {
                        let cur = (self.ch3.pos >> 1) as usize & 0xf;
                        self.wave[cur] = value;
                        self.ch3.ram[cur] = value;
                    }
                } else {
                    self.wave[i] = value;
                    self.ch3.ram[i] = value;
                }
            }
            _ => {}
        }
    }

    /// Extra length clocking (Pan Docs, "Obscure Behavior"): writing NRx4
    /// with the length-enable bit going 0→1 clocks the length timer once
    /// when the DIV-APU's next step is not a length step (fs_step odd). If
    /// that makes the length zero and the write did not also trigger, the
    /// channel is disabled.
    fn extra_length_clock(&mut self, chan: u8, was_on: bool, now_on: bool, trigger: bool) {
        if was_on || !now_on {
            return;
        }
        if self.fs_step & 1 == 0 {
            return;
        }
        if !self.length_is_nonzero(chan) {
            return;
        }
        let now_zero = self.dec_length(chan);
        if now_zero && !trigger {
            self.set_enabled(chan, false);
        }
    }

    fn length_is_nonzero(&self, chan: u8) -> bool {
        match chan {
            0 => self.ch1.length != 0,
            1 => self.ch2.length != 0,
            2 => self.ch3.length != 0,
            _ => self.ch4.length != 0,
        }
    }

    /// Decrement a channel's length; true when it reached zero.
    fn dec_length(&mut self, chan: u8) -> bool {
        let len = match chan {
            0 => &mut self.ch1.length,
            1 => &mut self.ch2.length,
            2 => &mut self.ch3.length,
            _ => &mut self.ch4.length,
        };
        if *len > 0 {
            *len -= 1;
        }
        *len == 0
    }

    fn set_enabled(&mut self, chan: u8, on: bool) {
        match chan {
            0 => self.ch1.enabled = on,
            1 => self.ch2.enabled = on,
            2 => self.ch3.enabled = on,
            _ => self.ch4.enabled = on,
        }
    }

    /// A trigger on a channel whose length is zero reloads it to the maximum
    /// (64, or 256 for wave). When the DIV-APU's next step does not clock
    /// length and length is enabled, the hardware loads max-1 instead.
    fn trigger_length(&mut self, chan: u8, max: u16) {
        let len = match chan {
            0 => &mut self.ch1.length,
            1 => &mut self.ch2.length,
            2 => &mut self.ch3.length,
            _ => &mut self.ch4.length,
        };
        let on = match chan {
            0 => self.ch1.length_on,
            1 => self.ch2.length_on,
            2 => self.ch3.length_on,
            _ => self.ch4.length_on,
        };
        if *len == 0 {
            *len = if on && self.fs_step & 1 != 0 { max - 1 } else { max };
        }
    }

    fn trigger_pulse1(&mut self) {
        self.trigger_length(0, 64);
        let c = &mut self.ch1;
        c.enabled = c.dac;
        c.timer = ((2048u16.wrapping_sub(c.freq)) as u64 * 4) << 16;
        c.duty_pos = 0;
        c.vol = self.nr12 >> 4;
        c.env_period = self.nr12 & 7;
        c.env_up = self.nr12 & 0x08 != 0;
        c.env_timer = if c.env_period == 0 { 8 } else { c.env_period };
        c.sweep_shadow = c.freq;
        c.sweep_timer = if c.sweep_period == 0 { 8 } else { c.sweep_period };
        c.sweep_enabled = c.sweep_period != 0 || c.sweep_shift != 0;
        c.sweep_neg_used = false;
        if c.sweep_shift != 0 {
            let next = self.sweep_calc();
            if next <= 2047 {
                self.ch1.sweep_shadow = next;
                self.ch1.freq = next;
            }
        }
    }
    fn trigger_pulse2(&mut self) {
        self.trigger_length(1, 64);
        let c = &mut self.ch2;
        c.enabled = c.dac;
        c.timer = ((2048u16.wrapping_sub(c.freq)) as u64 * 4) << 16;
        c.duty_pos = 0;
        c.vol = self.nr22 >> 4;
        c.env_period = self.nr22 & 7;
        c.env_up = self.nr22 & 0x08 != 0;
        c.env_timer = if c.env_period == 0 { 8 } else { c.env_period };
    }
    fn trigger_wave(&mut self) {
        self.trigger_length(2, 256);
        let c = &mut self.ch3;
        c.enabled = c.dac;
        c.timer = ((2048u16.wrapping_sub(c.freq)) as u64 * 2) << 16;
        c.pos = 0;
        c.playing = true;
        c.ram = self.wave;
    }
    fn trigger_noise(&mut self) {
        let period = self.noise_period() as u64;
        self.trigger_length(3, 64);
        let c = &mut self.ch4;
        c.enabled = c.dac;
        c.lfsr = 0x7fff;
        c.timer = period << 16;
        c.vol = self.nr42 >> 4;
        c.env_period = self.nr42 & 7;
        c.env_up = self.nr42 & 0x08 != 0;
        c.env_timer = if c.env_period == 0 { 8 } else { c.env_period };
    }

    fn noise_period(&self) -> u32 {
        let base = match self.ch4.div {
            0 => 8,
            1 => 16,
            2 => 32,
            3 => 48,
            4 => 64,
            5 => 80,
            6 => 96,
            _ => 112,
        };
        (base << self.ch4.shift).max(8)
    }

    /// Compute the next shadow frequency for the sweep, disabling the channel
    /// when it overflows past 2047.
    /// One sweep frequency calculation on the shadow register: new = shadow
    /// +/- (shadow >> shift). Addition overflow (> 2047) disables the
    /// channel. Subtraction can underflow in two's complement; a value
    /// above 2047 disables the channel too.
    fn sweep_calc(&mut self) -> u16 {
        let c = &mut self.ch1;
        let delta = c.sweep_shadow >> c.sweep_shift;
        let next = if c.sweep_down {
            c.sweep_neg_used = true;
            c.sweep_shadow.wrapping_sub(delta)
        } else {
            c.sweep_shadow.wrapping_add(delta)
        };
        if next > 2047 {
            c.enabled = false;
        }
        next
    }

    fn clock_frame_sequencer(&mut self) {
        let step = self.fs_step;
        self.fs_step = (self.fs_step + 1) & 7;
        // Length at steps 0, 2, 4, 6; envelope at 7; sweep at 2 and 6.
        if step & 1 == 0 {
            // Length counters.
            if self.ch1.length_on && self.ch1.length > 0 {
                self.ch1.length -= 1;
                if self.ch1.length == 0 {
                    self.ch1.enabled = false;
                }
            }
            if self.ch2.length_on && self.ch2.length > 0 {
                self.ch2.length -= 1;
                if self.ch2.length == 0 {
                    self.ch2.enabled = false;
                }
            }
            if self.ch3.length_on && self.ch3.length > 0 {
                self.ch3.length -= 1;
                if self.ch3.length == 0 {
                    self.ch3.enabled = false;
                }
            }
            if self.ch4.length_on && self.ch4.length > 0 {
                self.ch4.length -= 1;
                if self.ch4.length == 0 {
                    self.ch4.enabled = false;
                }
            }
        }
        if step == 7 {
            self.clock_envelope();
        }
        if step == 2 || step == 6 {
            self.clock_sweep();
        }
    }

    fn clock_envelope(&mut self) {
        for c in [&mut self.ch1, &mut self.ch2] {
            if c.enabled && c.env_period != 0 {
                if c.env_timer > 0 {
                    c.env_timer -= 1;
                }
                if c.env_timer == 0 {
                    c.env_timer = c.env_period;
                    if c.env_up {
                        if c.vol < 15 {
                            c.vol += 1;
                        }
                    } else if c.vol > 0 {
                        c.vol -= 1;
                    }
                }
            }
        }
        let c = &mut self.ch4;
        if c.enabled && c.env_period != 0 {
            if c.env_timer > 0 {
                c.env_timer -= 1;
            }
            if c.env_timer == 0 {
                c.env_timer = c.env_period;
                if c.env_up {
                    if c.vol < 15 {
                        c.vol += 1;
                    }
                } else if c.vol > 0 {
                    c.vol -= 1;
                }
            }
        }
    }

    fn clock_sweep(&mut self) {
        // The sweep timer keeps counting down whether or not the enabled
        // flag is set (writing period 0 only disables the calculation).
        if self.ch1.sweep_timer > 0 {
            self.ch1.sweep_timer -= 1;
        }
        if self.ch1.sweep_timer > 0 {
            return;
        }
        self.ch1.sweep_timer = if self.ch1.sweep_period == 0 { 8 } else { self.ch1.sweep_period };
        if !self.ch1.sweep_enabled || self.ch1.sweep_period == 0 {
            return;
        }
        // A calculation runs on every sweep clock: the overflow check applies
        // even when the individual step is zero (it just never writes back).
        let next = self.sweep_calc();
        if next <= 2047 && self.ch1.sweep_shift != 0 {
            self.ch1.sweep_shadow = next;
            self.ch1.freq = next;
            self.ch1.timer = ((2048u16.wrapping_sub(next)) as u64 * 4) << 16;
            // A second calculation can also disable the channel.
            let _ = self.sweep_calc();
        }
    }

    /// Advance by `t_cycles` T-cycles (the CPU clock) and emit samples.
    pub fn clock(&mut self, t_cycles: u32) {
        let t = (t_cycles as u64) << 16;
        // Channel timers run at the CPU clock, not at sample rate: the
        // wave RAM access window and the fast pulse frequencies need it.
        self.advance_channels(t);
        self.samp_acc += t;
        self.fs_timer += t;
        while self.samp_acc >= SAMPLE_PERIOD_Q16 {
            self.samp_acc -= SAMPLE_PERIOD_Q16;
            self.emit();
        }
        while self.fs_timer >= FS_PERIOD_Q16 {
            self.fs_timer -= FS_PERIOD_Q16;
            self.clock_frame_sequencer();
        }
    }

    fn advance_channels(&mut self, delta_q16: u64) {
        if !self.power_on() {
            return;
        }
        // Channel 1
        if self.ch1.enabled {
            let period = ((2048u16.wrapping_sub(self.ch1.freq)) as u64 * 4) << 16;
            let mut rem = delta_q16;
            while self.ch1.timer <= rem {
                rem -= self.ch1.timer;
                self.ch1.timer = period;
                self.ch1.duty_pos = (self.ch1.duty_pos + 1) & 7;
            }
            self.ch1.timer -= rem;
        }
        if self.ch2.enabled {
            let period = ((2048u16.wrapping_sub(self.ch2.freq)) as u64 * 4) << 16;
            let mut rem = delta_q16;
            while self.ch2.timer <= rem {
                rem -= self.ch2.timer;
                self.ch2.timer = period;
                self.ch2.duty_pos = (self.ch2.duty_pos + 1) & 7;
            }
            self.ch2.timer -= rem;
        }
        if self.ch3.enabled {
            let period = ((2048u16.wrapping_sub(self.ch3.freq)) as u64 * 2) << 16;
            let mut rem = delta_q16;
            while self.ch3.timer <= rem {
                rem -= self.ch3.timer;
                self.ch3.timer = period;
                self.ch3.pos = (self.ch3.pos + 1) & 31;
            }
            self.ch3.timer -= rem;
        }
        if self.ch4.enabled {
            if self.ch4.timer <= delta_q16 {
                self.ch4.timer += (self.noise_period() as u64) << 16;
                let fb = (self.ch4.lfsr & 1) ^ ((self.ch4.lfsr >> 1) & 1);
                self.ch4.lfsr = (self.ch4.lfsr >> 1) | (fb << 14);
                if self.ch4.width {
                    self.ch4.lfsr = (self.ch4.lfsr & !(1 << 6)) | (fb << 6);
                }
            } else {
                self.ch4.timer -= delta_q16;
            }
        }
    }

    /// True when the wave channel is within a few T-cycles of fetching its
    /// next sample byte (the DMG window where wave RAM access still works).
    fn wave_fetch_soon(&self) -> bool {
        const WINDOW_Q16: u64 = 8 << 16;
        self.ch3.timer <= WINDOW_Q16
    }

    fn ch1_sample(&self) -> f32 {
        const DUTY: [u8; 4] = [0b00000001, 0b10000001, 0b10000111, 0b01111110];
        let bit = (DUTY[self.ch1.duty as usize] >> (7 - self.ch1.duty_pos)) & 1;
        if bit != 0 { self.ch1.vol as f32 / 15.0 } else { -1.0 }
    }
    fn ch2_sample(&self) -> f32 {
        const DUTY: [u8; 4] = [0b00000001, 0b10000001, 0b10000111, 0b01111110];
        let bit = (DUTY[self.ch2.duty as usize] >> (7 - self.ch2.duty_pos)) & 1;
        if bit != 0 { self.ch2.vol as f32 / 15.0 } else { -1.0 }
    }
    fn ch3_sample(&self) -> f32 {
        let byte = self.ch3.ram[(self.ch3.pos / 2) as usize & 0xf];
        let nib = if self.ch3.pos & 1 == 0 { byte >> 4 } else { byte & 0x0f };
        let v = match self.ch3.vol_code {
            0 => 0.0,
            1 => 1.0,
            2 => 0.5,
            _ => 0.25,
        };
        // Centre around 0 to avoid a DC pop.
        ((nib as f32 / 7.5) - 1.0) * v
    }
    fn ch4_sample(&self) -> f32 {
        let bit = self.ch4.lfsr & 1;
        if bit == 0 { self.ch4.vol as f32 / 15.0 } else { -1.0 }
    }

    fn emit(&mut self) {
        if !self.capture || !self.power_on() {
            return;
        }
        let mut left = 0.0f32;
        let mut right = 0.0f32;
        let s1 = if self.ch1.enabled { self.ch1_sample() } else { 0.0 };
        let s2 = if self.ch2.enabled { self.ch2_sample() } else { 0.0 };
        let s3 = if self.ch3.enabled { self.ch3_sample() } else { 0.0 };
        let s4 = if self.ch4.enabled { self.ch4_sample() } else { 0.0 };
        let p = self.nr51;
        if p & 0x10 != 0 { left += s1; }
        if p & 0x20 != 0 { left += s2; }
        if p & 0x40 != 0 { left += s3; }
        if p & 0x80 != 0 { left += s4; }
        if p & 0x01 != 0 { right += s1; }
        if p & 0x02 != 0 { right += s2; }
        if p & 0x04 != 0 { right += s3; }
        if p & 0x08 != 0 { right += s4; }
        let lvol = ((self.nr50 >> 4) & 7) as f32 / 7.0 + 1.0 / 7.0;
        let rvol = (self.nr50 & 7) as f32 / 7.0 + 1.0 / 7.0;
        left = left / 4.0 * lvol;
        right = right / 4.0 * rvol;
        // A gentle high-pass removes the constant offset of pulse lows.
        let raw = (left + right) * 0.5;
        let out = raw - self.hp;
        self.hp += (raw - self.hp) * 0.02;
        let s = (out.clamp(-1.0, 1.0) * 32767.0) as i16;
        // Interleaved stereo.
        self.samples.push(s);
        self.samples.push(s);
    }

    /// Take the samples captured so far and clear the buffer.
    pub fn drain_samples(&mut self) -> Vec<i16> {
        let out = std::mem::take(&mut self.samples);
        if out.capacity() > 1 << 20 {
            // Give back oversized buffers from a long run.
            self.samples = Vec::new();
        } else {
            self.samples = out.clone();
        }
        self.samples.clear();
        out
    }

    /// Append captured samples to `out` and keep the buffer's capacity.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        out.append(&mut self.samples);
    }

    pub fn save(&self, w: &mut Writer) {
        w.u8(self.nr10);
        w.u8(self.nr11);
        w.u8(self.nr12);
        w.u8(self.nr13);
        w.u8(self.nr14);
        w.u8(self.nr21);
        w.u8(self.nr22);
        w.u8(self.nr23);
        w.u8(self.nr24);
        w.u8(self.nr30);
        w.u8(self.nr31);
        w.u8(self.nr32);
        w.u8(self.nr33);
        w.u8(self.nr34);
        w.u8(self.nr41);
        w.u8(self.nr42);
        w.u8(self.nr43);
        w.u8(self.nr44);
        w.u8(self.nr50);
        w.u8(self.nr51);
        w.u8(self.nr52);
        w.bytes(&self.wave);
        w.u8(self.fs_step);
        w.u64(self.fs_timer);
        w.u64(self.samp_acc);
        w.u8(self.wave_pos);
        for c in [&self.ch1, &self.ch2] {
            w.bool(c.enabled);
            w.bool(c.dac);
            w.u16(c.length);
            w.u16(c.freq);
            w.u64(c.timer);
            w.u8(c.duty_pos);
            w.u8(c.duty);
            w.u8(c.vol);
            w.u8(c.env_period);
            w.u8(c.env_timer);
            w.bool(c.env_up);
            w.u8(c.sweep_period);
            w.u8(c.sweep_timer);
            w.u8(c.sweep_shift);
            w.bool(c.sweep_down);
            w.u16(c.sweep_shadow);
            w.bool(c.sweep_enabled);
            w.bool(c.sweep_neg_used);
            w.bool(c.length_on);
        }
        let c = &self.ch3;
        w.bool(c.enabled);
        w.bool(c.dac);
        w.u16(c.length);
        w.u16(c.freq);
        w.u64(c.timer);
        w.u8(c.pos);
        w.u8(c.vol_code);
        w.bool(c.length_on);
        w.bytes(&c.ram);
        w.bool(c.playing);
        let c = &self.ch4;
        w.bool(c.enabled);
        w.bool(c.dac);
        w.u16(c.length);
        w.u64(c.timer);
        w.u8(c.shift);
        w.u8(c.div);
        w.bool(c.width);
        w.u16(c.lfsr);
        w.u8(c.vol);
        w.u8(c.env_period);
        w.u8(c.env_timer);
        w.bool(c.env_up);
        w.bool(c.length_on);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.nr10 = r.u8()?;
        self.nr11 = r.u8()?;
        self.nr12 = r.u8()?;
        self.nr13 = r.u8()?;
        self.nr14 = r.u8()?;
        self.nr21 = r.u8()?;
        self.nr22 = r.u8()?;
        self.nr23 = r.u8()?;
        self.nr24 = r.u8()?;
        self.nr30 = r.u8()?;
        self.nr31 = r.u8()?;
        self.nr32 = r.u8()?;
        self.nr33 = r.u8()?;
        self.nr34 = r.u8()?;
        self.nr41 = r.u8()?;
        self.nr42 = r.u8()?;
        self.nr43 = r.u8()?;
        self.nr44 = r.u8()?;
        self.nr50 = r.u8()?;
        self.nr51 = r.u8()?;
        self.nr52 = r.u8()?;
        self.wave.copy_from_slice(r.bytes(16)?);
        self.fs_step = r.u8()?;
        self.fs_timer = r.u64()?;
        self.samp_acc = r.u64()?;
        self.wave_pos = r.u8()?;
        for c in [&mut self.ch1, &mut self.ch2] {
            c.enabled = r.bool()?;
            c.dac = r.bool()?;
            c.length = r.u16()?;
            c.freq = r.u16()?;
            c.timer = r.u64()?;
            c.duty_pos = r.u8()?;
            c.duty = r.u8()?;
            c.vol = r.u8()?;
            c.env_period = r.u8()?;
            c.env_timer = r.u8()?;
            c.env_up = r.bool()?;
            c.sweep_period = r.u8()?;
            c.sweep_timer = r.u8()?;
            c.sweep_shift = r.u8()?;
            c.sweep_down = r.bool()?;
            c.sweep_shadow = r.u16()?;
            c.sweep_enabled = r.bool()?;
            c.sweep_neg_used = r.bool()?;
            c.length_on = r.bool()?;
        }
        let c = &mut self.ch3;
        c.enabled = r.bool()?;
        c.dac = r.bool()?;
        c.length = r.u16()?;
        c.freq = r.u16()?;
        c.timer = r.u64()?;
        c.pos = r.u8()?;
        c.vol_code = r.u8()?;
        c.length_on = r.bool()?;
        c.ram.copy_from_slice(r.bytes(16)?);
        c.playing = r.bool()?;
        let c = &mut self.ch4;
        c.enabled = r.bool()?;
        c.dac = r.bool()?;
        c.length = r.u16()?;
        c.timer = r.u64()?;
        c.shift = r.u8()?;
        c.div = r.u8()?;
        c.width = r.bool()?;
        c.lfsr = r.u16()?;
        c.vol = r.u8()?;
        c.env_period = r.u8()?;
        c.env_timer = r.u8()?;
        c.env_up = r.bool()?;
        c.length_on = r.bool()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Channel timers run at the CPU clock, not at sample rate: a fast
    /// pulse frequency must complete many duty steps in one sample period.
    #[test]
    fn pulse_timer_runs_at_cpu_clock() {
        let mut a = Apu::new();
        a.write(0xff26, 0x80); // power on
        a.write(0xff24, 0x77);
        a.write(0xff25, 0xff);
        a.write(0xff11, 0x80); // 50% duty
        a.write(0xff12, 0xf0); // full volume, DAC on
        a.write(0xff13, 0xf8); // freq low
        a.write(0xff14, 0x87); // trigger, freq high = 7 -> 0x7f8
        // Period = (2048-0x7f8)*4 = 32 T-cycles. In 1000 T, ~31 duty steps.
        let before = a.ch1.duty_pos;
        for _ in 0..250 {
            a.clock(4);
        }
        assert_ne!(a.ch1.duty_pos, before);
    }

    /// NR33 updates the wave frequency without touching the countdown; a
    /// period change has to take effect on the next reload (cgb 12 test 7).
    #[test]
    fn wave_frequency_follows_nr33() {
        let mut a = Apu::with_mode(true);
        a.write(0xff26, 0x80);
        a.write(0xff30, 0x00);
        a.write(0xff31, 0x11);
        a.write(0xff1a, 0x80);
        a.write(0xff1c, 0x20);
        a.write(0xff1d, 0x00);
        a.write(0xff1e, 0x87); // trigger, freq 0x700
        a.write(0xff1d, 0xf0); // NR33 low byte -> freq 0x7f0
        assert_eq!(a.ch3.freq, 0x7f0);
        // The in-flight countdown is still the old 512 T one; after it fires
        // the reload uses the new fast period of (2048-0x7f0)*2 = 32 T.
        for _ in 0..128 {
            a.clock(4); // 512 T
        }
        assert_eq!(a.ch3.pos, 1);
        for _ in 0..16 {
            a.clock(4); // 64 T = two more 32 T steps
        }
        assert_eq!(a.ch3.pos, 3);
    }
}

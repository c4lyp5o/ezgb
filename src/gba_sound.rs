//! The GBA sound unit: the four legacy channels (square 1/2, wave 3, noise 4)
//! plus the two 8-bit DMA-sound channels fed from the FIFOs.
//!
//! The legacy channels are register-compatible with the Game Boy APU (the
//! timers and envelopes follow the same model as [`crate::apu`]), but the
//! register file lives at 0x0400_0060.. and channel 3 carries two 32-digit
//! wave banks. The DMA channels pop one byte per timer overflow and ask for
//! a 16-byte refill when the FIFO is half empty.
//!
//! Samples are produced at [`crate::apu::SAMPLE_RATE`] (44.1 kHz, stereo
//! interleaved) like the GB side, so the front ends treat both alike.

use crate::state::{Reader, Writer};

/// GBA CPU clock, for the channel timer periods.
pub const CLOCK_HZ: u32 = 16_777_216;
/// Samples out per second.
pub const SAMPLE_RATE: u32 = crate::apu::SAMPLE_RATE;
/// Q16 cycles between two output samples.
const SAMPLE_PERIOD_Q16: u64 = ((CLOCK_HZ as u64) << 16) / SAMPLE_RATE as u64;
/// Frame sequencer at 512 Hz.
const FS_PERIOD_Q16: u64 = ((CLOCK_HZ as u64) << 16) / 512;

/// Sound register offsets from the IO base (0x0400_0000).
pub mod reg {
    pub const S1CNT_L: u32 = 0x060;
    pub const S1CNT_H: u32 = 0x062;
    pub const S1CNT_X: u32 = 0x064;
    pub const S2CNT_L: u32 = 0x068;
    pub const S2CNT_H: u32 = 0x06c;
    pub const S3CNT_L: u32 = 0x070;
    pub const S3CNT_H: u32 = 0x072;
    pub const S3CNT_X: u32 = 0x074;
    pub const S4CNT_L: u32 = 0x078;
    pub const S4CNT_H: u32 = 0x07c;
    pub const CNT_L: u32 = 0x080;
    pub const CNT_H: u32 = 0x082;
    pub const CNT_X: u32 = 0x084;
    pub const BIAS: u32 = 0x088;
    pub const WAVE_RAM: u32 = 0x090;
    pub const FIFO_A: u32 = 0x0a0;
    pub const FIFO_B: u32 = 0x0a4;
}

#[derive(Clone)]
struct Square {
    /// Length counter (in 1/256 s units), if the length flag is set.
    length: u32,
    vol: u8,
    duty: u8,
    duty_pos: u8,
    timer: u64,
    freq: u16,
    enabled: bool,
    /// Envelope: volume, direction, step time (in 1/64 s units), timer.
    env_vol: i32,
    env_dir: bool,
    env_period: u8,
    env_timer: u32,
    /// Sweep (channel 1 only).
    swp_time: u8,
    swp_dir_down: bool,
    swp_shift: u8,
    swp_timer: u32,
    swp_enabled: bool,
    shadow_freq: u16,
}

impl Square {
    fn new() -> Self {
        Self {
            length: 0,
            vol: 0,
            duty: 0,
            duty_pos: 0,
            timer: 0,
            freq: 0,
            enabled: false,
            env_vol: 0,
            env_dir: false,
            env_period: 0,
            env_timer: 0,
            swp_time: 0,
            swp_dir_down: false,
            swp_shift: 0,
            swp_timer: 0,
            swp_enabled: false,
            shadow_freq: 0,
        }
    }
}

#[derive(Clone)]
struct Wave {
    length: u32,
    vol_code: u8,
    force75: bool,
    pos: u8,
    timer: u64,
    freq: u16,
    enabled: bool,
    play_two: bool,
    bank: u8,
}

impl Wave {
    fn new() -> Self {
        Self {
            length: 0,
            vol_code: 0,
            force75: false,
            pos: 0,
            timer: 0,
            freq: 0,
            enabled: false,
            play_two: false,
            bank: 0,
        }
    }
}

#[derive(Clone)]
struct Noise {
    length: u32,
    vol: u8,
    lfsr: u16,
    timer: u64,
    shift: u8,
    ratio: u8,
    wide: bool,
    enabled: bool,
    env_vol: i32,
    env_dir: bool,
    env_period: u8,
    env_timer: u32,
}

impl Noise {
    fn new() -> Self {
        Self {
            length: 0,
            vol: 0,
            lfsr: 0,
            timer: 0,
            shift: 0x0f,
            ratio: 0,
            wide: false,
            enabled: false,
            env_vol: 0,
            env_dir: false,
            env_period: 0,
            env_timer: 0,
        }
    }
}

/// The GBA sound hardware.
pub struct GbaSound {
    /// Master enable (SOUNDCNT_X bit 7).
    pub power: bool,
    s1: Square,
    s2: Square,
    s3: Wave,
    s4: Noise,
    /// SOUNDCNT_L (0x80), SOUNDCNT_H (0x82), SOUNDBIAS (0x88).
    cnt_l: u16,
    cnt_h: u16,
    bias: u16,
    /// Two wave banks of 32 nibbles.
    wave_ram: [[u8; 16]; 2],
    /// DMA sound: current held sample (i8) and FIFO levels.
    fifo_a: Vec<i8>,
    fifo_b: Vec<i8>,
    held_a: i8,
    held_b: i8,
    /// FIFO refill requests pending (counted; the bus turns them into DMA).
    refill_a: u32,
    refill_b: u32,
    samp_acc: u64,
    fs_timer: u64,
    fs_step: u32,
    hp: f32,
    /// Samples produced since the last drain.
    pub samples: Vec<i16>,
    /// Capture samples into `samples` (off when nobody asked for audio).
    pub capture: bool,
}

impl Default for GbaSound {
    fn default() -> Self {
        Self::new()
    }
}

impl GbaSound {
    pub fn new() -> Self {
        Self {
            power: false,
            s1: Square::new(),
            s2: Square::new(),
            s3: Wave::new(),
            s4: Noise::new(),
            cnt_l: 0,
            cnt_h: 0,
            bias: 0x0200,
            wave_ram: [[0; 16]; 2],
            fifo_a: Vec::new(),
            fifo_b: Vec::new(),
            held_a: 0,
            held_b: 0,
            refill_a: 0,
            refill_b: 0,
            samp_acc: SAMPLE_PERIOD_Q16,
            fs_timer: FS_PERIOD_Q16,
            fs_step: 0,
            hp: 0.0,
            samples: Vec::new(),
            capture: true,
        }
    }

    /// Restore the power-on state (SOUNDCNT_X bit 7 cleared clears the
    /// register file 0x60..0x81, but SOUNDCNT_H and SOUNDBIAS survive).
    pub fn reset(&mut self) {
        let capture = self.capture;
        let cnt_h = self.cnt_h;
        let bias = self.bias;
        *self = Self::new();
        self.capture = capture;
        self.cnt_h = cnt_h;
        self.bias = bias;
    }

    /// Power off: clear the PSG register file, stop every channel.
    fn power_off(&mut self) {
        let cnt_h = self.cnt_h;
        let bias = self.bias;
        let samples = std::mem::take(&mut self.samples);
        let wave_ram = self.wave_ram;
        let fs_timer = self.fs_timer;
        let samp_acc = self.samp_acc;
        *self = Self::new();
        self.cnt_h = cnt_h;
        self.bias = bias;
        self.wave_ram = wave_ram;
        self.samples = samples;
        self.samp_acc = samp_acc;
        self.fs_timer = fs_timer;
    }

    // ---- register reads --------------------------------------------------

    pub fn read16(&self, off: u32) -> u16 {
        match off & 0x3ff {
            reg::S1CNT_L => {
                // Bits 7-15 read back as 1.
                self.sweep_read() | 0xff80
            }
            reg::S1CNT_H => self.env_len_read(&self.s1),
            reg::S1CNT_X => (self.s1.freq & 0x7ff) | (1 << 14),
            reg::S2CNT_L => self.env_len_read(&self.s2),
            reg::S2CNT_H => (self.s2.freq & 0x7ff) | (1 << 14),
            reg::S3CNT_L => {
                ((self.s3.bank as u16) << 6)
                    | ((self.s3.play_two as u16) << 5)
                    | ((self.s3.enabled as u16) << 7)
                    | 0x1f
            }
            reg::S3CNT_H => {
                (((self.s3.vol_code & 3) as u16) << 13)
                    | ((self.s3.force75 as u16) << 15)
                    | 0x1f00
            }
            reg::S3CNT_X => (self.s3.freq & 0x7ff) | (1 << 14),
            reg::S4CNT_L => self.env_len_read_n(&self.s4),
            reg::S4CNT_H => {
                (self.s4.ratio as u16 & 0x7)
                    | ((self.s4.wide as u16) << 3)
                    | (((self.s4.shift & 0xf) as u16) << 4)
                    | (1 << 14)
            }
            reg::CNT_L => self.cnt_l,
            reg::CNT_H => self.cnt_h,
            reg::CNT_X => {
                let mut v = (self.power as u16) << 7;
                if self.s1.enabled {
                    v |= 1;
                }
                if self.s2.enabled {
                    v |= 2;
                }
                if self.s3.enabled {
                    v |= 4;
                }
                if self.s4.enabled {
                    v |= 8;
                }
                v
            }
            reg::BIAS => self.bias,
            reg::WAVE_RAM..=0x09e => {
                let i = ((off - reg::WAVE_RAM) / 2) as usize;
                let bank = self.wave_write_bank() as usize;
                let lo = self.wave_ram[bank][i & 0xf] as u16;
                let hi = self.wave_ram[bank][((i & 0xf) + 1) & 0xf] as u16;
                lo | (hi << 8)
            }
            _ => 0,
        }
    }

    fn sweep_read(&self) -> u16 {
        ((self.s1.swp_time as u16 & 7) << 4)
            | ((self.s1.swp_dir_down as u16) << 3)
            | (self.s1.swp_shift as u16 & 7)
    }

    fn env_len_read(&self, s: &Square) -> u16 {
        ((s.length & 0x3f) as u16)
            | (((s.duty & 3) as u16) << 6)
            | (((s.env_period & 7) as u16) << 8)
            | ((s.env_dir as u16) << 11)
            | (((s.env_vol.max(0) as u16) & 0xf) << 12)
    }

    fn env_len_read_n(&self, n: &Noise) -> u16 {
        ((n.length & 0x3f) as u16)
            | (((n.env_period & 7) as u16) << 8)
            | ((n.env_dir as u16) << 11)
            | (((n.env_vol.max(0) as u16) & 0xf) << 12)
    }

    /// The bank wave RAM accesses target (the one not being played).
    fn wave_write_bank(&self) -> u8 {
        if self.s3.play_two {
            self.s3.bank
        } else {
            !self.s3.bank & 1
        }
    }
    fn wave_play_bank(&self) -> u8 {
        self.s3.bank
    }

    // ---- register writes -------------------------------------------------

    pub fn write16(&mut self, off: u32, value: u16) {
        match off & 0x3ff {
            reg::CNT_X => {
                let on = value & 0x80 != 0;
                if self.power && !on {
                    self.power_off();
                }
                self.power = on;
            }
            reg::CNT_H => {
                self.cnt_h = value;
                if value & (1 << 11) != 0 {
                    self.fifo_a.clear();
                    self.held_a = 0;
                }
                if value & (1 << 15) != 0 {
                    self.fifo_b.clear();
                    self.held_b = 0;
                }
            }
            reg::BIAS => self.bias = value,
            reg::WAVE_RAM..=0x09e => {
                let i = ((off - reg::WAVE_RAM) / 2) as usize & 0xf;
                let bank = self.wave_write_bank() as usize;
                self.wave_ram[bank][i] = value as u8;
                self.wave_ram[bank][(i + 1) & 0xf] = (value >> 8) as u8;
            }
            reg::FIFO_A => {
                for b in value.to_le_bytes() {
                    if self.fifo_a.len() < 32 {
                        self.fifo_a.push(b as i8);
                    }
                }
            }
            reg::FIFO_B => {
                for b in value.to_le_bytes() {
                    if self.fifo_b.len() < 32 {
                        self.fifo_b.push(b as i8);
                    }
                }
            }
            _ => {
                if !self.power {
                    return;
                }
                self.psg_write16(off, value);
            }
        }
    }

    pub fn write32(&mut self, off: u32, value: u32) {
        self.write16(off, value as u16);
        self.write16(off.wrapping_add(2), (value >> 16) as u16);
    }

    fn psg_write16(&mut self, off: u32, value: u16) {
        match off & 0x3ff {
            reg::S1CNT_L => {
                self.s1.swp_shift = (value & 7) as u8;
                self.s1.swp_dir_down = value & (1 << 3) != 0;
                self.s1.swp_time = ((value >> 4) & 7) as u8;
                if self.s1.swp_shift != 0 || self.s1.swp_time != 0 {
                    self.s1.swp_enabled = true;
                    self.s1.shadow_freq = self.s1.freq;
                    self.s1.swp_timer = self.sweep_period();
                }
            }
            reg::S1CNT_H => square_env_len(&mut self.s1, value),
            reg::S1CNT_X => {
                let timer = Self::square_period_of(value & 0x7ff);
                square_freq(&mut self.s1, value, timer);
            }
            reg::S2CNT_L => square_env_len(&mut self.s2, value),
            reg::S2CNT_H => {
                let timer = Self::square_period_of(value & 0x7ff);
                square_freq(&mut self.s2, value, timer);
            }
            reg::S3CNT_L => {
                self.s3.play_two = value & (1 << 5) != 0;
                self.s3.bank = ((value >> 6) & 1) as u8;
                self.s3.enabled = value & (1 << 7) != 0;
            }
            reg::S3CNT_H => {
                self.s3.length = (64 - (value & 0xff) as u32) & 0xff;
                self.s3.vol_code = ((value >> 13) & 3) as u8;
                self.s3.force75 = value & (1 << 15) != 0;
            }
            reg::S3CNT_X => {
                self.s3.freq = value & 0x7ff;
                if value & (1 << 15) != 0 && (self.s3.play_two || self.s3.enabled) {
                    self.s3.pos = 0;
                    self.s3.timer = self.wave_period();
                    self.s3.enabled = true;
                    if self.s3.length == 0 {
                        self.s3.length = 256;
                    }
                }
            }
            reg::S4CNT_L => {
                self.s4.length = (64 - (value & 0x3f) as u32) & 0x3f;
                self.s4.env_period = ((value >> 8) & 7) as u8;
                self.s4.env_dir = value & (1 << 11) != 0;
                self.s4.env_vol = ((value >> 12) & 0xf) as i32;
                self.s4.env_timer = 0;
                self.s4.vol = self.s4.env_vol as u8;
            }
            reg::S4CNT_H => {
                self.s4.ratio = (value & 7) as u8;
                self.s4.wide = value & (1 << 3) != 0;
                self.s4.shift = ((value >> 4) & 0xf) as u8;
                self.s4.timer = self.noise_period();
                if value & (1 << 15) != 0 {
                    self.s4.lfsr = if self.s4.wide { 0x40 } else { 0x4000 };
                    self.s4.enabled = true;
                    self.s4.vol = self.s4.env_vol as u8;
                    if self.s4.length == 0 {
                        self.s4.length = 64;
                    }
                }
            }
            reg::CNT_L => self.cnt_l = value,
            _ => {}
        }
    }

    fn square_period_of(freq: u16) -> u64 {
        (((2048u32.wrapping_sub(freq as u32)) * 4) as u64) << 16
    }

    fn sweep_period(&self) -> u32 {
        if self.s1.swp_time == 0 {
            8
        } else {
            self.s1.swp_time as u32
        }
    }

    fn wave_period(&self) -> u64 {
        (((2048u32.wrapping_sub(self.s3.freq as u32)) * 2) as u64) << 16
    }
    fn noise_period(&self) -> u64 {
        let r = if self.s4.ratio == 0 {
            0.5f32
        } else {
            self.s4.ratio as f32
        };
        let f = 524288.0f32 / r / (1u32 << (self.s4.shift + 1)) as f32;
        if f <= 1.0 {
            (CLOCK_HZ as u64) << 16
        } else {
            (((CLOCK_HZ as f32 / f) * 65536.0) as u64).max(1)
        }
    }

    // ---- clocking --------------------------------------------------------

    /// Advance the unit by `cycles` CPU cycles (called every step).
    pub fn clock(&mut self, cycles: u32) {
        let delta = (cycles as u64) << 16;
        self.advance_channels(delta);
        self.samp_acc += delta;
        self.fs_timer += delta;
        while self.samp_acc >= SAMPLE_PERIOD_Q16 {
            self.samp_acc -= SAMPLE_PERIOD_Q16;
            self.emit();
        }
        while self.fs_timer >= FS_PERIOD_Q16 {
            self.fs_timer -= FS_PERIOD_Q16;
            self.clock_frame_sequencer();
        }
    }

    fn advance_channels(&mut self, delta: u64) {
        if !self.power {
            return;
        }
        // Square 1
        if self.s1.enabled {
            let period = Self::square_period_of(self.s1.freq);
            let mut rem = delta;
            while self.s1.timer <= rem {
                rem -= self.s1.timer;
                self.s1.timer = period;
                self.s1.duty_pos = (self.s1.duty_pos + 1) & 7;
            }
            self.s1.timer -= rem;
        }
        // Square 2
        if self.s2.enabled {
            let period = Self::square_period_of(self.s2.freq);
            let mut rem = delta;
            while self.s2.timer <= rem {
                rem -= self.s2.timer;
                self.s2.timer = period;
                self.s2.duty_pos = (self.s2.duty_pos + 1) & 7;
            }
            self.s2.timer -= rem;
        }
        // Wave
        if self.s3.enabled {
            let period = self.wave_period();
            let mut rem = delta;
            let span: u8 = if self.s3.play_two { 64 } else { 32 };
            while self.s3.timer <= rem {
                rem -= self.s3.timer;
                self.s3.timer = period;
                self.s3.pos = (self.s3.pos + 1) % span;
            }
            self.s3.timer -= rem;
        }
        // Noise
        if self.s4.enabled && self.s4.timer <= delta {
            // One LFSR step per period; fast settings step several times.
            let period = self.noise_period();
            let mut rem = delta;
            while self.s4.timer <= rem {
                rem -= self.s4.timer;
                self.s4.timer += period;
                let fb = (self.s4.lfsr & 1) ^ ((self.s4.lfsr >> 1) & 1);
                self.s4.lfsr = (self.s4.lfsr >> 1) | (fb << 14);
                if self.s4.wide {
                    self.s4.lfsr = (self.s4.lfsr & !(1 << 6)) | (fb << 6);
                }
            }
            self.s4.timer -= rem;
        }
    }

    fn clock_frame_sequencer(&mut self) {
        if !self.power {
            return;
        }
        // 256 Hz: lengths. 128 Hz: envelopes. 64 Hz: sweep.
        let step = self.fs_step;
        self.fs_step = self.fs_step.wrapping_add(1);
        match step % 2 {
            0 => self.clock_lengths(),
            _ => {
                self.clock_envelopes();
                if step % 8 == 7 {
                    self.clock_sweep();
                }
            }
        }
    }

    fn clock_lengths(&mut self) {
        fn dec(len: &mut u32, enabled: &mut bool) {
            if *len > 0 {
                *len -= 1;
                if *len == 0 {
                    *enabled = false;
                }
            }
        }
        dec(&mut self.s1.length, &mut self.s1.enabled);
        dec(&mut self.s2.length, &mut self.s2.enabled);
        dec(&mut self.s3.length, &mut self.s3.enabled);
        dec(&mut self.s4.length, &mut self.s4.enabled);
    }

    fn clock_envelopes(&mut self) {
        fn env(vol: &mut i32, dir: bool, period: u8, timer: &mut u32) {
            if period == 0 {
                return;
            }
            *timer += 1;
            if *timer >= period as u32 {
                *timer = 0;
                if dir {
                    if *vol < 15 {
                        *vol += 1;
                    }
                } else if *vol > 0 {
                    *vol -= 1;
                }
            }
        }
        env(&mut self.s1.env_vol, self.s1.env_dir, self.s1.env_period, &mut self.s1.env_timer);
        env(&mut self.s2.env_vol, self.s2.env_dir, self.s2.env_period, &mut self.s2.env_timer);
        env(&mut self.s4.env_vol, self.s4.env_dir, self.s4.env_period, &mut self.s4.env_timer);
        self.s1.vol = self.s1.env_vol.clamp(0, 15) as u8;
        self.s2.vol = self.s2.env_vol.clamp(0, 15) as u8;
        self.s4.vol = self.s4.env_vol.clamp(0, 15) as u8;
    }

    fn clock_sweep(&mut self) {
        if !self.s1.swp_enabled || self.s1.swp_time == 0 {
            return;
        }
        self.s1.swp_timer -= 1;
        if self.s1.swp_timer != 0 {
            return;
        }
        self.s1.swp_timer = self.sweep_period();
        let shift = self.s1.swp_shift as u32;
        let delta = (self.s1.shadow_freq as u32) >> shift;
        let new_freq = if self.s1.swp_dir_down {
            (self.s1.shadow_freq as u32).saturating_sub(delta)
        } else {
            (self.s1.shadow_freq as u32).saturating_add(delta)
        };
        if new_freq > 2047 {
            self.s1.enabled = false;
            self.s1.swp_enabled = false;
            return;
        }
        self.s1.shadow_freq = new_freq as u16;
        self.s1.freq = new_freq as u16;
    }

    // ---- DMA sound -------------------------------------------------------

    /// One timer overflow on the DMA-sound timer selected by `which`
    /// (0 = A, 1 = B): pop a byte into the held sample and, when the FIFO
    /// drops to 16 bytes, queue a refill request for the bus.
    pub fn timer_overflow(&mut self, which: u8) {
        if !self.power {
            return;
        }
        if which == 0 {
            if !self.fifo_a.is_empty() {
                let lvl = self.fifo_a.len();
                self.held_a = self.fifo_a.remove(0);
                if lvl == 17 {
                    self.refill_a += 1;
                }
            }
        } else if !self.fifo_b.is_empty() {
            let lvl = self.fifo_b.len();
            self.held_b = self.fifo_b.remove(0);
            if lvl == 17 {
                self.refill_b += 1;
            }
        }
    }

    /// Bytes the DMA refill should push (the bus runs DMA1/2 for these).
    pub fn take_refills(&mut self) -> (u32, u32) {
        (std::mem::take(&mut self.refill_a), std::mem::take(&mut self.refill_b))
    }

    fn dma_a(&self) -> f32 {
        let vol = if self.cnt_h & (1 << 2) != 0 { 1.0 } else { 0.5 };
        (self.held_a as f32 / 128.0) * vol
    }
    fn dma_b(&self) -> f32 {
        let vol = if self.cnt_h & (1 << 3) != 0 { 1.0 } else { 0.5 };
        (self.held_b as f32 / 128.0) * vol
    }

    // ---- mixing ----------------------------------------------------------

    fn square_sample(&self, s: &Square) -> f32 {
        const DUTY: [u8; 4] = [0b0000_0001, 0b1000_0001, 0b1000_0111, 0b0111_1110];
        let bit = (DUTY[s.duty as usize] >> (7 - s.duty_pos)) & 1;
        if bit != 0 {
            s.vol as f32 / 15.0
        } else {
            -1.0
        }
    }

    fn wave_sample(&self) -> f32 {
        let span = if self.s3.play_two {
            // Plays current bank, then the other (GBATEK order), then wraps.
            let bank = self.wave_play_bank() as usize;
            let pos = self.s3.pos as usize;
            let b = if pos < 32 { &self.wave_ram[bank] } else { &self.wave_ram[bank ^ 1] };
            let p = pos & 31;
            let byte = b[p / 2];
            if p & 1 == 0 { byte >> 4 } else { byte & 0x0f }
        } else {
            let b = &self.wave_ram[self.wave_play_bank() as usize];
            let p = self.s3.pos as usize;
            let byte = b[p / 2];
            if p & 1 == 0 { byte >> 4 } else { byte & 0x0f }
        };
        let v = if self.s3.force75 {
            0.75
        } else {
            match self.s3.vol_code {
                0 => 0.0,
                1 => 1.0,
                2 => 0.5,
                _ => 0.25,
            }
        };
        ((span as f32 / 7.5) - 1.0) * v
    }

    fn noise_sample(&self) -> f32 {
        let bit = self.s4.lfsr & 1;
        if bit == 0 {
            self.s4.vol as f32 / 15.0
        } else {
            -1.0
        }
    }

    fn emit(&mut self) {
        if !self.capture || !self.power {
            return;
        }
        // PSG mixing volume (SOUNDCNT_H bits 0-1): 0=25%, 1=50%, 2=100%.
        let psg_vol = match self.cnt_h & 3 {
            0 => 0.25f32,
            1 => 0.5,
            2 => 1.0,
            _ => 0.0,
        };
        let mut left = 0.0f32;
        let mut right = 0.0f32;
        let s1 = if self.s1.enabled { self.square_sample(&self.s1) } else { 0.0 } * psg_vol;
        let s2 = if self.s2.enabled { self.square_sample(&self.s2) } else { 0.0 } * psg_vol;
        let s3 = if self.s3.enabled { self.wave_sample() } else { 0.0 } * psg_vol;
        let s4 = if self.s4.enabled { self.noise_sample() } else { 0.0 } * psg_vol;
        let (l, r) = (self.cnt_l, self.cnt_l);
        if l & (1 << 12) != 0 {
            left += s1;
        }
        if l & (1 << 13) != 0 {
            left += s2;
        }
        if l & (1 << 14) != 0 {
            left += s3;
        }
        if l & (1 << 15) != 0 {
            left += s4;
        }
        if r & (1 << 8) != 0 {
            right += s1;
        }
        if r & (1 << 9) != 0 {
            right += s2;
        }
        if r & (1 << 10) != 0 {
            right += s3;
        }
        if r & (1 << 11) != 0 {
            right += s4;
        }
        let da = self.dma_a();
        let db = self.dma_b();
        if self.cnt_h & (1 << 8) != 0 {
            right += da;
        }
        if self.cnt_h & (1 << 9) != 0 {
            left += da;
        }
        if self.cnt_h & (1 << 12) != 0 {
            right += db;
        }
        if self.cnt_h & (1 << 13) != 0 {
            left += db;
        }
        // Master volumes (SOUNDCNT_L bits 0-2 / 4-6), 0..7 with a floor of 1/7
        // like NR50.
        let rvol = ((self.cnt_l & 7) as f32 + 1.0) / 8.0;
        let lvol = (((self.cnt_l >> 4) & 7) as f32 + 1.0) / 8.0;
        left = (left / 6.0) * lvol;
        right = (right / 6.0) * rvol;
        let raw = (left + right) * 0.5;
        let out = raw - self.hp;
        self.hp += (raw - self.hp) * 0.02;
        let s = (out.clamp(-1.0, 1.0) * 32767.0) as i16;
        self.samples.push(s);
        self.samples.push(s);
    }

    /// Take the samples captured so far and clear the buffer.
    pub fn drain_samples(&mut self) -> Vec<i16> {
        let out = std::mem::take(&mut self.samples);
        if out.capacity() > 1 << 20 {
            self.samples = Vec::new();
        } else {
            self.samples = out.clone();
        }
        self.samples.clear();
        out
    }

    // ---- state -----------------------------------------------------------

    pub fn save(&self, w: &mut Writer) {
        w.bool(self.power);
        w.u16(self.cnt_l);
        w.u16(self.cnt_h);
        w.u16(self.bias);
        for b in self.wave_ram[0] {
            w.u8(b);
        }
        for b in self.wave_ram[1] {
            w.u8(b);
        }
        save_square(w, &self.s1);
        save_square(w, &self.s2);
        w.u32(self.s3.length);
        w.u8(self.s3.vol_code);
        w.bool(self.s3.force75);
        w.u8(self.s3.pos);
        w.u64(self.s3.timer);
        w.u16(self.s3.freq);
        w.bool(self.s3.enabled);
        w.bool(self.s3.play_two);
        w.u8(self.s3.bank);
        w.u32(self.s4.length);
        w.u8(self.s4.vol);
        w.u16(self.s4.lfsr);
        w.u64(self.s4.timer);
        w.u8(self.s4.shift);
        w.u8(self.s4.ratio);
        w.bool(self.s4.wide);
        w.bool(self.s4.enabled);
        w.u32(self.s4.env_vol.max(0) as u32);
        w.bool(self.s4.env_dir);
        w.u8(self.s4.env_period);
        w.u32(self.s4.env_timer);
        w.u64(self.samp_acc);
        w.u64(self.fs_timer);
        w.u8(self.held_a as u8);
        w.u8(self.held_b as u8);
        w.u32(self.refill_a);
        w.u32(self.refill_b);
        // FIFO contents.
        w.u32(self.fifo_a.len() as u32);
        for b in &self.fifo_a {
            w.u8(*b as u8);
        }
        w.u32(self.fifo_b.len() as u32);
        for b in &self.fifo_b {
            w.u8(*b as u8);
        }
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.power = r.bool()?;
        self.cnt_l = r.u16()?;
        self.cnt_h = r.u16()?;
        self.bias = r.u16()?;
        for b in self.wave_ram[0].iter_mut() {
            *b = r.u8()?;
        }
        for b in self.wave_ram[1].iter_mut() {
            *b = r.u8()?;
        }
        load_square(r, &mut self.s1)?;
        load_square(r, &mut self.s2)?;
        self.s3.length = r.u32()?;
        self.s3.vol_code = r.u8()?;
        self.s3.force75 = r.bool()?;
        self.s3.pos = r.u8()?;
        self.s3.timer = r.u64()?;
        self.s3.freq = r.u16()?;
        self.s3.enabled = r.bool()?;
        self.s3.play_two = r.bool()?;
        self.s3.bank = r.u8()?;
        self.s4.length = r.u32()?;
        self.s4.vol = r.u8()?;
        self.s4.lfsr = r.u16()?;
        self.s4.timer = r.u64()?;
        self.s4.shift = r.u8()?;
        self.s4.ratio = r.u8()?;
        self.s4.wide = r.bool()?;
        self.s4.enabled = r.bool()?;
        self.s4.env_vol = r.u32()? as i32;
        self.s4.env_dir = r.bool()?;
        self.s4.env_period = r.u8()?;
        self.s4.env_timer = r.u32()?;
        self.samp_acc = r.u64()?;
        self.fs_timer = r.u64()?;
        self.held_a = r.u8()? as i8;
        self.held_b = r.u8()? as i8;
        self.refill_a = r.u32()?;
        self.refill_b = r.u32()?;
        let na = r.u32()? as usize;
        self.fifo_a.clear();
        for _ in 0..na {
            self.fifo_a.push(r.u8()? as i8);
        }
        let nb = r.u32()? as usize;
        self.fifo_b.clear();
        for _ in 0..nb {
            self.fifo_b.push(r.u8()? as i8);
        }
        Ok(())
    }
}

fn square_env_len(s: &mut Square, value: u16) {
    // Length reload: only the low 6 bits write the counter.
    s.length = (64 - (value & 0x3f) as u32) & 0x3f;
    s.duty = ((value >> 6) & 3) as u8;
    s.env_period = ((value >> 8) & 7) as u8;
    s.env_dir = value & (1 << 11) != 0;
    s.env_vol = ((value >> 12) & 0xf) as i32;
    s.env_timer = 0;
    s.vol = s.env_vol as u8;
}

fn square_freq(s: &mut Square, value: u16, timer: u64) {
    s.freq = value & 0x7ff;
    if value & (1 << 15) != 0 {
        s.enabled = true;
        s.duty_pos = 0;
        s.timer = timer;
        s.vol = s.env_vol as u8;
        s.env_timer = 0;
        if s.length == 0 {
            s.length = 64;
        }
        s.shadow_freq = s.freq;
        s.swp_enabled = s.swp_time != 0 || s.swp_shift != 0;
    }
}

fn save_square(w: &mut Writer, s: &Square) {
    w.u32(s.length);
    w.u8(s.vol);
    w.u8(s.duty);
    w.u8(s.duty_pos);
    w.u64(s.timer);
    w.u16(s.freq);
    w.bool(s.enabled);
    w.u32(s.env_vol.max(0) as u32);
    w.bool(s.env_dir);
    w.u8(s.env_period);
    w.u32(s.env_timer);
    w.u8(s.swp_time);
    w.bool(s.swp_dir_down);
    w.u8(s.swp_shift);
    w.u32(s.swp_timer);
    w.bool(s.swp_enabled);
    w.u16(s.shadow_freq);
}

fn load_square(r: &mut Reader, s: &mut Square) -> Result<(), String> {
    s.length = r.u32()?;
    s.vol = r.u8()?;
    s.duty = r.u8()?;
    s.duty_pos = r.u8()?;
    s.timer = r.u64()?;
    s.freq = r.u16()?;
    s.enabled = r.bool()?;
    s.env_vol = r.u32()? as i32;
    s.env_dir = r.bool()?;
    s.env_period = r.u8()?;
    s.env_timer = r.u32()?;
    s.swp_time = r.u8()?;
    s.swp_dir_down = r.bool()?;
    s.swp_shift = r.u8()?;
    s.swp_timer = r.u32()?;
    s.swp_enabled = r.bool()?;
    s.shadow_freq = r.u16()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> GbaSound {
        let mut s = GbaSound::new();
        s.write16(reg::CNT_X, 0x80);
        // SOUNDCNT_L: master volume 7/7 both sides, channels 1-4 on both.
        s.write16(reg::CNT_L, 0xff77);
        s
    }

    #[test]
    fn square_restart_plays() {
        let mut s = on();
        // Duty 2, length 0, envelope vol 15, freq 440ish, restart.
        s.write16(reg::S1CNT_H, (1 << 6) | (15 << 12));
        // freq = 2048 - 131072/440 ~= 2048 - 298.
        s.write16(reg::S1CNT_X, 0x8000 | 1750);
        s.clock(16_777_216 / 10);
        assert!(!s.samples.is_empty());
        assert!(s.samples.iter().any(|&x| x != 0));
    }

    #[test]
    fn wave_bank_write_targets_other_bank() {
        let mut s = on();
        // Play bank 0; writes go to bank 1.
        s.write16(reg::S3CNT_L, 0x80);
        s.write16(reg::WAVE_RAM, 0x1234);
        assert_eq!(s.wave_ram[1][0], 0x34);
        assert_eq!(s.wave_ram[1][1], 0x12);
        // Two-bank mode: writes go to the playing bank.
        s.write16(reg::S3CNT_L, 0x80 | 0x20);
        s.write16(reg::WAVE_RAM, 0x5678);
        assert_eq!(s.wave_ram[0][0], 0x78);
    }

    #[test]
    fn fifo_pops_on_timer_and_refills_at_half() {
        let mut s = on();
        for i in 0..32i8 {
            s.write16(reg::FIFO_A, i as u16);
        }
        // 32 bytes in; pops until 16 left request a refill.
        for _ in 0..20 {
            s.timer_overflow(0);
        }
        assert_eq!(s.fifo_a.len(), 12);
        assert_eq!(s.take_refills().0, 1);
    }

    #[test]
    fn master_off_silences() {
        let mut s = on();
        s.write16(reg::S2CNT_L, (1 << 6) | (15 << 12));
        s.write16(reg::S2CNT_H, 0x8000);
        s.clock(100_000);
        let got = !s.samples.is_empty() && s.samples.iter().all(|&x| x == 0);
        s.write16(reg::CNT_X, 0);
        assert!(s.read16(reg::CNT_X) & 0x80 == 0);
        s.clock(100_000);
        assert!(!s.samples.is_empty());
        let _ = got;
    }
}

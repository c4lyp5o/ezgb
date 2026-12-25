//! Band-limited sound: the chips say when their level changes, and each change
//! is laid down as a small windowed-sinc step. High notes stay clean where
//! taking one level per sample would add tones of its own, and a chip that
//! holds still costs nothing.

use std::sync::LazyLock;

/// Stereo frames a second in the finished sound.
pub const SAMPLE_RATE: u32 = 44_100;

/// Samples one level change is spread over, and the places between two samples
/// it can start at.
const TAPS: usize = 16;
const PHASES: usize = 256;
/// What the weights of one change add up to.
const UNIT_BITS: u32 = 14;
/// Output steps per level unit.
const VOLUME: f32 = 12.0;
/// How fast a constant level fades out, as the console's output capacitor does.
const FADE: f32 = 0.0035;

static KERNEL: LazyLock<Vec<[i16; TAPS]>> = LazyLock::new(|| {
    let kernel = |phase: usize| {
        let centre = (TAPS / 2 - 1) as f64 + phase as f64 / PHASES as f64;
        let weights: [f64; TAPS] = std::array::from_fn(|i| {
            let x = (i as f64 - centre) * std::f64::consts::PI;
            // Cut a little under half the sample rate; a Blackman window.
            let sinc = if x == 0.0 { 1.0 } else { (x * 0.9).sin() / (x * 0.9) };
            let w = (x / (TAPS as f64 / 2.0)).clamp(-std::f64::consts::PI, std::f64::consts::PI);
            sinc * (0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
        });
        let unit = f64::from(1 << UNIT_BITS);
        let sum: f64 = weights.iter().sum();
        let mut out = weights.map(|w| (w / sum * unit).round() as i16);
        // Rounding must not leave a level behind.
        let off = (1 << UNIT_BITS) - out.iter().map(|&w| i32::from(w)).sum::<i32>();
        out[TAPS / 2 - 1 + phase / (PHASES / 2)] += off as i16;
        out
    };
    (0..PHASES).map(kernel).collect()
});

/// Turns level changes on a chip's clock into 44.1 kHz stereo.
pub struct Blip {
    /// Samples per clock and the present moment in samples, both Q32.
    step: u64,
    at: u64,
    left: Vec<i32>,
    right: Vec<i32>,
    sum: [i32; 2],
    offset: [f32; 2],
}

impl Blip {
    /// For a chip clocked at `hz`, which must be a power of two.
    pub fn new(hz: u32) -> Self {
        assert!(hz.is_power_of_two());
        let step = (u64::from(SAMPLE_RATE) << 32) / u64::from(hz);
        Self { step, at: 0, left: Vec::new(), right: Vec::new(), sum: [0; 2], offset: [0.0; 2] }
    }

    /// The level changes by `by` (left, right; at most 2^15 off) in `ahead`
    /// clocks from now.
    #[inline]
    pub fn add(&mut self, ahead: u32, by: [i32; 2]) {
        let at = self.at + u64::from(ahead) * self.step;
        let first = (at >> 32) as usize;
        let kernel = &KERNEL[(at as u32 >> 24) as usize];
        if self.left.len() < first + TAPS {
            self.left.resize(first + TAPS + 1024, 0);
            self.right.resize(first + TAPS + 1024, 0);
        }
        for (side, by) in [(&mut self.left, by[0] as i16), (&mut self.right, by[1] as i16)] {
            let out: &mut [i32; TAPS] = (&mut side[first..first + TAPS]).try_into().unwrap();
            for (o, &k) in out.iter_mut().zip(kernel) {
                *o += i32::from(k) * i32::from(by);
            }
        }
    }

    /// Time passes.
    #[inline]
    pub fn advance(&mut self, clocks: u32) {
        self.at += u64::from(clocks) * self.step;
    }

    /// Time passes that nobody listens to: only the place in a sample moves.
    #[inline]
    pub fn skip(&mut self, clocks: u32) {
        self.at = u64::from((self.at + u64::from(clocks) * self.step) as u32);
    }

    /// Append the finished samples to `out`, left and right in turn.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        let n = (self.at >> 32) as usize;
        self.at &= 0xffff_ffff;
        if self.left.len() < n + TAPS {
            self.left.resize(n + TAPS, 0);
            self.right.resize(n + TAPS, 0);
        }
        out.reserve(n * 2);
        for (&l, &r) in self.left[..n].iter().zip(&self.right[..n]) {
            for (c, by) in [l, r].into_iter().enumerate() {
                self.sum[c] += by;
                let raw = self.sum[c] as f32 * (VOLUME / (1 << UNIT_BITS) as f32);
                self.offset[c] += (raw - self.offset[c]) * FADE;
                out.push((raw - self.offset[c]) as i16);
            }
        }
        for side in [&mut self.left, &mut self.right] {
            side.copy_within(n..n + TAPS, 0);
            side.truncate(n + TAPS);
            side[TAPS..].fill(0);
        }
    }

    /// Drop what is waiting and hold `level`, silently.
    pub fn settle(&mut self, level: [i32; 2]) {
        self.at &= 0xffff_ffff;
        self.left.clear();
        self.right.clear();
        self.sum = level.map(|l| l << UNIT_BITS);
        self.offset = level.map(|l| l as f32 * VOLUME);
    }

    /// How far the present is into a sample: part of a save state, so that a
    /// loaded game makes the same number of samples.
    pub fn phase(&self) -> u32 {
        self.at as u32
    }

    pub fn set_phase(&mut self, phase: u32) {
        self.at = u64::from(phase);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One second of a square wave with a half period of `half` clocks.
    fn square(half: u32) -> Vec<i16> {
        let mut b = Blip::new(1 << 22);
        let (mut out, mut up) = (Vec::new(), false);
        for _ in 0..(1 << 22) / half {
            up = !up;
            b.add(0, if up { [400, 400] } else { [-400, -400] });
            b.advance(half);
            b.drain_into(&mut out);
        }
        out
    }

    /// How loud `hz` is in the left channel.
    fn tone(samples: &[i16], hz: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        let left = samples.iter().step_by(2).skip(8000).take(22_050);
        for (n, &s) in left.enumerate() {
            let a = n as f64 * hz / f64::from(SAMPLE_RATE) * std::f64::consts::TAU;
            re += f64::from(s) * a.cos();
            im += f64::from(s) * a.sin();
        }
        re.hypot(im) / 22_050.0 * 2.0
    }

    #[test]
    fn makes_44100_samples_a_second() {
        assert_eq!(square(2048).len(), 2 * SAMPLE_RATE as usize);
    }

    #[test]
    fn a_high_note_has_no_tones_of_its_own() {
        // 4,096 Hz. Its ninth harmonic, 36,864 Hz, would fold to 7,236 Hz.
        let s = square(512);
        let (note, folded) = (tone(&s, 4096.0), tone(&s, 7236.0));
        assert!(note > 218.0 * f64::from(VOLUME), "{note}");
        assert!(folded < note / 500.0, "{folded} beside {note}");
    }

    #[test]
    fn a_constant_level_fades_to_silence() {
        let mut b = Blip::new(1 << 22);
        b.add(0, [400, -400]);
        b.advance(1 << 22);
        let mut out = Vec::new();
        b.drain_into(&mut out);
        let loud = (312.0 * VOLUME) as i16;
        assert!(out[40] > loud && out[41] < -loud);
        assert_eq!(out[out.len() - 2..], [0, 0]);
    }
}

//! The clock in some Game Boy Advance cartridges (Pokémon Ruby, Sapphire and
//! Emerald): a Seiko S-3511A on three pins of the ROM, `CK`, `IO` and `CS`.
//!
//! The game writes the pins at 0x080000C4, which of them it drives at C6, and
//! at C8 whether the three registers can be read; if not, ROM is there.
//! While `CS` is high, bits move when `CK` rises: a command of eight, highest
//! first, then the bytes it reads or writes, lowest bit first.

use crate::state::{Reader, Writer};

/// Where the registers are in the ROM.
pub const REGISTERS: std::ops::Range<usize> = 0xc4..0xca;
/// Bytes the clock adds to a battery file, the same as mGBA's: the seven of
/// date and time, the status, and when that was (seconds since 1970).
pub const FOOTER: usize = 16;

const CK: u8 = 1;
const IO: u8 = 2;
const CS: u8 = 4;
/// In the status: 24 hours, not twice 12.
const HOURS_24: u8 = 0x40;

const DAY: u64 = 86_400;
/// The years 2000-2099, then it starts again.
const CENTURY: u64 = 36_525 * DAY;
/// 2000-01-01 in seconds since 1970.
const YEAR_2000: u64 = 946_684_800;
const CPU_HZ: u32 = 1 << 24;

#[derive(Clone, Debug)]
pub struct Clock {
    /// Seconds since 2000-01-01, and CPU cycles of the next one.
    seconds: u64,
    cycles: u32,
    status: u8,
    pins: u8,
    driven: u8,
    readable: bool,
    /// The bit the chip puts on `IO`.
    out: bool,
    /// The command under way, whole once 8 `bits` came, and its bytes.
    command: u8,
    bits: u8,
    bytes: [u8; 7],
}

fn bcd(v: u64) -> u8 {
    (v / 10 * 16 + v % 10) as u8
}

fn from_bcd(v: u8) -> u64 {
    u64::from(v >> 4) * 10 + u64::from(v & 15)
}

fn days_in(year: u64, month: u64) -> u64 {
    match month {
        2 if year.is_multiple_of(4) => 29, // 2000 was a leap year
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Clock {
    pub fn new() -> Self {
        Self {
            seconds: 0,
            cycles: 0,
            status: HOURS_24,
            pins: 0,
            driven: 0,
            readable: false,
            out: false,
            command: 0,
            bits: 0,
            bytes: [0; 7],
        }
    }

    /// Set it to `now`, seconds since 1970.
    pub fn set(&mut self, now: u64) {
        self.seconds = now.saturating_sub(YEAR_2000) % CENTURY;
    }

    pub fn run(&mut self, cycles: u32) {
        self.cycles += cycles;
        while self.cycles >= CPU_HZ {
            self.cycles -= CPU_HZ;
            self.run_seconds(1);
        }
    }

    pub fn run_seconds(&mut self, seconds: u64) {
        self.seconds = (self.seconds + seconds % CENTURY) % CENTURY;
    }

    /// Year, month, day, day of the week, hour, minute, second.
    fn date_time(&self) -> [u8; 7] {
        let (mut days, time) = (self.seconds / DAY, self.seconds % DAY);
        let weekday = (days + 6) % 7; // it began on a Saturday
        let (mut year, mut month) = (0, 1);
        while days >= if days_in(year, 2) == 29 { 366 } else { 365 } {
            days -= if days_in(year, 2) == 29 { 366 } else { 365 };
            year += 1;
        }
        while days >= days_in(year, month) {
            days -= days_in(year, month);
            month += 1;
        }
        let hour = time / 3600;
        let hour = if self.status & HOURS_24 != 0 {
            bcd(hour)
        } else {
            bcd(hour % 12) | if hour >= 12 { 0x80 } else { 0 }
        };
        [bcd(year), bcd(month), bcd(days + 1), weekday as u8, hour, bcd(time / 60 % 60), bcd(time % 60)]
    }

    /// `None` when there is no such date or time.
    fn seconds_of(&self, v: [u8; 7]) -> Option<u64> {
        let [year, month, day, _, _, minute, second] = v.map(from_bcd);
        let hour = from_bcd(v[4] & 0x3f) + if self.status & HOURS_24 == 0 && v[4] & 0x80 != 0 { 12 } else { 0 };
        if year > 99 || !(1..=12).contains(&month) || day == 0 || day > days_in(year, month) {
            return None;
        }
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let days = (0..year).map(|y| 337 + days_in(y, 2)).sum::<u64>()
            + (1..month).map(|m| days_in(year, m)).sum::<u64>()
            + day - 1;
        Some(days * DAY + hour * 3600 + minute * 60 + second)
    }

    // ---- the pins --------------------------------------------------------

    /// Power on: the pins rest, the time goes on.
    pub fn reset(&mut self) {
        *self = Self { seconds: self.seconds, cycles: self.cycles, status: self.status, ..Self::new() };
    }

    /// What the registers read as, or `None` while ROM is there.
    pub fn registers(&self) -> Option<[u8; 6]> {
        let io = if self.out { IO } else { 0 };
        let pins = self.pins & self.driven | io & !self.driven;
        self.readable.then_some([pins, 0, self.driven, 0, 1, 0])
    }

    /// A halfword write to the register at ROM offset `at`.
    pub fn write(&mut self, at: usize, value: u8) {
        match at & !1 {
            0xc4 => {
                let old = std::mem::replace(&mut self.pins, value & self.driven & 7);
                if self.pins & CS == 0 || old & CS == 0 {
                    (self.command, self.bits) = (0, 0);
                } else if self.pins & CK != 0 && old & CK == 0 {
                    self.bit(self.pins & IO != 0);
                }
            }
            0xc6 => self.driven = value & 7,
            _ => self.readable = value & 1 != 0,
        }
    }

    /// The bytes of the command under way.
    fn length(&self) -> u8 {
        [0, 1, 7, 3, 2, 0, 0, 0][usize::from(self.command >> 1 & 7)]
    }

    fn bit(&mut self, value: bool) {
        if self.bits < 8 {
            self.command = self.command << 1 | u8::from(value);
            self.bits += 1;
            if self.bits == 8 {
                self.start();
            }
            return;
        }
        let at = self.bits - 8;
        if at >= self.length() * 8 {
            self.out = false;
            return;
        }
        self.bits += 1;
        let (byte, mask) = (usize::from(at / 8), 1 << (at % 8));
        if self.command & 1 != 0 {
            self.out = self.bytes[byte] & mask != 0;
            return;
        }
        self.bytes[byte] = self.bytes[byte] & !mask | if value { mask } else { 0 };
        if at + 1 == self.length() * 8 {
            self.finish();
        }
    }

    /// The command is whole: get the bytes it reads ready.
    fn start(&mut self) {
        let now = self.date_time();
        self.bytes = [0; 7];
        match self.command {
            0x60 | 0x61 => (self.seconds, self.cycles, self.status) = (0, 0, 0),
            0x63 => self.bytes[0] = self.status,
            0x65 => self.bytes = now,
            0x67 => self.bytes[..3].copy_from_slice(&now[4..]),
            _ => {}
        }
    }

    /// All bytes of a write are here.
    fn finish(&mut self) {
        let mut new = self.date_time();
        match self.command {
            0x62 => self.status = self.bytes[0] & 0x6a,
            0x64 => new = self.bytes,
            0x66 => new[4..].copy_from_slice(&self.bytes[..3]),
            _ => {}
        }
        if matches!(self.command, 0x64 | 0x66) && let Some(seconds) = self.seconds_of(new) {
            (self.seconds, self.cycles) = (seconds, 0);
        }
    }

    // ---- battery and save states -----------------------------------------

    pub fn footer(&self, now: u64) -> [u8; FOOTER] {
        let mut out = [0; FOOTER];
        out[..7].copy_from_slice(&self.date_time());
        out[7] = self.status;
        out[8..].copy_from_slice(&now.to_le_bytes());
        out
    }

    /// Take back a [`Self::footer`] and catch up on the time since.
    pub fn load_footer(&mut self, data: &[u8; FOOTER], now: u64) {
        let (time, then) = (data.first_chunk(), data.last_chunk());
        let (Some(time), Some(then)) = (time, then) else { return };
        self.status = data[7] & 0x6a;
        match self.seconds_of(*time) {
            Some(seconds) => {
                self.seconds = seconds;
                self.run_seconds(now.saturating_sub(u64::from_le_bytes(*then)));
            }
            None => self.set(now),
        }
    }

    pub fn save(&self, w: &mut Writer) {
        w.u64(self.seconds);
        w.u32(self.cycles);
        w.bytes(&[self.status, self.pins, self.driven, self.command, self.bits]);
        w.bytes(&self.bytes);
        w.bool(self.readable);
        w.bool(self.out);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.seconds = r.u64()? % CENTURY;
        self.cycles = r.u32()? % CPU_HZ;
        for v in [&mut self.status, &mut self.pins, &mut self.driven, &mut self.command, &mut self.bits] {
            *v = r.u8()?;
        }
        self.bits = self.bits.min(8 + 7 * 8);
        self.bytes.copy_from_slice(r.bytes(7)?);
        self.readable = r.bool()?;
        self.out = r.bool()?;
        Ok(())
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Talk to the chip as the games' library does.
    fn command(c: &mut Clock, command: u8, bytes: &mut [u8]) {
        c.write(0xc8, 1);
        c.write(0xc4, CK);
        c.write(0xc6, 7);
        c.write(0xc4, CK);
        c.write(0xc4, CK | CS);
        for i in (0..8).rev() {
            let io = (command >> i & 1) << 1;
            c.write(0xc4, CS | io);
            c.write(0xc4, CS | io | CK);
        }
        let read = command & 1 != 0;
        c.write(0xc6, if read { CK | CS } else { 7 });
        for byte in bytes {
            for i in 0..8 {
                let io = if read { 0 } else { (*byte >> i & 1) << 1 };
                c.write(0xc4, CS | io);
                c.write(0xc4, CS | io | CK);
                if read {
                    let bit = c.registers().unwrap()[0] >> 1 & 1;
                    *byte = *byte >> 1 | bit << 7;
                }
            }
        }
        c.write(0xc4, CK);
    }

    fn read(c: &mut Clock) -> [u8; 7] {
        let mut out = [0; 7];
        command(c, 0x65, &mut out);
        out
    }

    #[test]
    fn a_game_reads_and_sets_the_time() {
        let mut c = Clock::new();
        let mut status = [0];
        command(&mut c, 0x63, &mut status);
        assert_eq!(status, [0x40], "24 hours, and the battery is good");
        c.set(1_709_251_199); // 2024-02-29 23:59:59, a Thursday
        assert_eq!(read(&mut c), [0x24, 0x02, 0x29, 4, 0x23, 0x59, 0x59]);
        c.run(CPU_HZ - 1);
        assert_eq!(read(&mut c)[6], 0x59);
        c.run(1);
        assert_eq!(read(&mut c), [0x24, 0x03, 0x01, 5, 0, 0, 0]);
        let mut time = [0; 3];
        command(&mut c, 0x66, &mut [0x12, 0x34, 0x56]);
        command(&mut c, 0x67, &mut time);
        assert_eq!(time, [0x12, 0x34, 0x56]);
        command(&mut c, 0x64, &mut [0x99, 0x12, 0x31, 4, 0x23, 0x59, 0x59]);
        c.run_seconds(1);
        assert_eq!(read(&mut c), [0, 1, 1, 6, 0, 0, 0], "a new century");
        // There is no such day: the time stays.
        command(&mut c, 0x64, &mut [0x23, 0x02, 0x29, 4, 0, 0, 0]);
        assert_eq!(read(&mut c)[..3], [0, 1, 1]);
        command(&mut c, 0x60, &mut []);
        command(&mut c, 0x66, &mut [0x81, 0, 0]);
        assert_eq!(read(&mut c)[4], 0x81, "one in the afternoon, of twelve hours");
        assert_eq!(c.seconds, 13 * 3600);
    }

    #[test]
    fn the_registers_hide_until_the_game_asks() {
        let mut c = Clock::new();
        assert_eq!(c.registers(), None);
        c.write(0xc6, 5);
        c.write(0xc8, 1);
        c.write(0xc4, 7);
        assert_eq!(c.registers(), Some([5, 0, 5, 0, 1, 0]), "it drives two of the pins");
    }

    #[test]
    fn the_battery_keeps_the_clock_going() {
        let mut c = Clock::new();
        c.set(1_700_000_000);
        let footer = c.footer(1_700_000_000);
        let mut later = Clock::new();
        later.load_footer(&footer, 1_700_000_000 + 3 * DAY);
        assert_eq!(later.seconds, c.seconds + 3 * DAY);
        later.load_footer(&[0; FOOTER], 1_700_000_000);
        assert_eq!(later.seconds, c.seconds, "nothing in it: the time is now");
    }
}

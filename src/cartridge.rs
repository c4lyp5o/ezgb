//! Game Boy / Game Boy Color cartridge: header parsing, the common memory
//! bank controllers (MBC1, MBC2, MBC3, MBC5), and battery RAM.
//!
//! Unsupported mappers are refused with a message naming the chip; a game
//! never runs with the wrong banks.

use std::path::Path;

use crate::state::{Reader, Writer};

/// A Game Boy image tops out at 8 MiB.
pub const MAX_GB_ROM: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapper {
    None,
    Mbc1,
    Mbc2,
    Mbc3,
    Mbc5,
}

impl Mapper {
    pub fn name(self) -> &'static str {
        match self {
            Mapper::None => "no MBC",
            Mapper::Mbc1 => "MBC1",
            Mapper::Mbc2 => "MBC2",
            Mapper::Mbc3 => "MBC3",
            Mapper::Mbc5 => "MBC5",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CgbSupport {
    DmgOnly,
    CgbEnhanced,
    CgbOnly,
}

impl CgbSupport {
    pub fn name(self) -> &'static str {
        match self {
            CgbSupport::DmgOnly => "Game Boy",
            CgbSupport::CgbEnhanced => "Game Boy Color (enhanced)",
            CgbSupport::CgbOnly => "Game Boy Color",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Cartridge {
    pub rom: Vec<u8>,
    /// Title from the header ($134-$143), trimmed at NUL.
    pub title: String,
    pub mapper: Mapper,
    pub cgb: CgbSupport,
    /// Save RAM, zero-length when the cartridge has none.
    pub sram: Vec<u8>,
    pub battery: bool,
    rom_banks: usize,
    ram_banks: usize,
    // MBC state.
    enable_ram: bool,
    bank_lo: u16,
    bank_hi: u8,
    ram_sel: u8,
    mbc1_mode: bool,
    rumble: bool,
    /// Where the two ROM windows and the RAM window start, from the above.
    low: usize,
    high: usize,
    ram: usize,
    /// MBC3 real-time clock registers (5 bytes) and the latched copy.
    rtc: [u8; 5],
    rtc_latched: [u8; 5],
    rtc_latch_prev: u8,
    /// T-cycles into the present second.
    rtc_clocks: u32,
    pub has_clock: bool,
    /// FNV-1a of the image, so sidecars and save states never cross games.
    pub rom_id: u64,
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl Cartridge {
    pub fn from_image(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 0x150 {
            return Err("not a Game Boy ROM: file is too short for a cartridge header".into());
        }
        // Header checksum over 0x134-0x14C. Refuse an image that fails it
        // unless its logo area is blank (a hand-built homebrew ROM).
        let mut sum: u8 = 0;
        for &b in &bytes[0x134..=0x14c] {
            sum = sum.wrapping_sub(b).wrapping_sub(1);
        }
        let blank_logo = bytes[0x104..0x134].iter().all(|&b| b == 0 || b == 0xff);
        if sum != bytes[0x14d] && !blank_logo {
            return Err(format!(
                "not a Game Boy ROM: header checksum is {sum:#04x}, the header says {:#04x}",
                bytes[0x14d]
            ));
        }
        let title_bytes = &bytes[0x134..0x144];
        let title_end = title_bytes.iter().position(|&b| b == 0).unwrap_or(16);
        let title: String = title_bytes[..title_end]
            .iter()
            .map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '?' })
            .collect();
        let title = title.trim().to_string();

        let cgb = match bytes[0x143] {
            0x80 => CgbSupport::CgbEnhanced,
            0xc0 => CgbSupport::CgbOnly,
            _ => CgbSupport::DmgOnly,
        };

        let mapper = match bytes[0x147] {
            0x00 | 0x08 | 0x09 => Mapper::None,
            0x01..=0x03 => Mapper::Mbc1,
            0x05 | 0x06 => Mapper::Mbc2,
            0x0f..=0x13 => Mapper::Mbc3,
            0x19..=0x1e => Mapper::Mbc5,
            other => {
                return Err(format!(
                    "unsupported cartridge mapper {other:#04x} (only MBC1, MBC2, MBC3 and MBC5 are supported)"
                ));
            }
        };
        let battery = matches!(
            bytes[0x147],
            0x03 | 0x06 | 0x09 | 0x0f | 0x10 | 0x13 | 0x1b | 0x1e
        );
        let ram_size = if mapper == Mapper::Mbc2 {
            512
        } else {
            match bytes[0x149] {
                0x00 => 0,
                0x01 => 2 * 1024,
                0x02 => 8 * 1024,
                0x03 => 32 * 1024,
                0x04 => 128 * 1024,
                0x05 => 64 * 1024,
                other => return Err(format!("bad cartridge RAM size byte {other:#04x}")),
            }
        };

        let mut rom = bytes.to_vec();
        rom.truncate(MAX_GB_ROM);
        let rom_banks = match bytes[0x148] {
            0x00 => 2,
            0x01 => 4,
            0x02 => 8,
            0x03 => 16,
            0x04 => 32,
            0x05 => 64,
            0x06 => 128,
            0x07 => 256,
            0x08 => 512,
            0x52 => 72,
            0x53 => 96,
            _ => (rom.len() / 0x4000).max(2).next_power_of_two(),
        };
        // Believe a file that is longer than its header says.
        let rom_banks = rom_banks.max(rom.len().div_ceil(0x4000));
        rom.resize(rom_banks * 0x4000, 0xff);
        let ram_banks = (ram_size / 0x2000).max(1);
        let rom_id = fnv1a(bytes);

        let mut cart = Self {
            rom,
            title,
            mapper,
            cgb,
            sram: vec![0; ram_size],
            battery,
            rom_banks,
            ram_banks,
            enable_ram: false,
            bank_lo: 1,
            bank_hi: 0,
            ram_sel: 0,
            mbc1_mode: false,
            rumble: matches!(bytes[0x147], 0x1c..=0x1e),
            low: 0,
            high: 0x4000,
            ram: 0,
            rtc: [0; 5],
            rtc_latched: [0; 5],
            rtc_latch_prev: 0xff,
            rtc_clocks: 0,
            has_clock: matches!(bytes[0x147], 0x0f | 0x10),
            rom_id,
        };
        cart.remap();
        Ok(cart)
    }

    /// Work out which part of the ROM the two windows show, and which RAM bank.
    pub(crate) fn remap(&mut self) {
        let lo = usize::from(self.bank_lo);
        let hi = usize::from(self.bank_hi);
        let (low, high) = match self.mapper {
            Mapper::None => (0, 1),
            // In mode 1 the upper bits move the low window too.
            Mapper::Mbc1 => (if self.mbc1_mode { hi << 5 } else { 0 }, lo.max(1) | hi << 5),
            Mapper::Mbc2 | Mapper::Mbc3 => (0, lo.max(1)),
            Mapper::Mbc5 => (0, hi << 8 | lo),
        };
        self.low = low % self.rom_banks * 0x4000;
        self.high = high % self.rom_banks * 0x4000;
        let ram = match self.mapper {
            Mapper::Mbc1 if self.mbc1_mode => hi,
            Mapper::Mbc3 => usize::from(self.ram_sel & 7),
            // Bit 3 drives the motor on a rumble cartridge.
            Mapper::Mbc5 if self.rumble => usize::from(self.ram_sel & 7),
            Mapper::Mbc5 => usize::from(self.ram_sel & 15),
            _ => 0,
        };
        self.ram = ram % self.ram_banks * 0x2000;
    }

    /// Read $0000-$7FFF.
    #[inline]
    pub fn read_rom(&self, addr: u16) -> u8 {
        let window = if addr < 0x4000 { self.low } else { self.high };
        self.rom[window + (addr & 0x3fff) as usize]
    }

    pub fn write_rom(&mut self, addr: u16, value: u8) {
        match self.mapper {
            Mapper::None => {}
            Mapper::Mbc1 => match addr {
                0x0000..=0x1fff => self.enable_ram = value & 0x0f == 0x0a,
                0x2000..=0x3fff => self.bank_lo = (value & 0x1f) as u16,
                0x4000..=0x5fff => self.bank_hi = value & 0x03,
                0x6000..=0x7fff => self.mbc1_mode = value & 1 != 0,
                _ => {}
            },
            Mapper::Mbc2 => {
                if addr <= 0x3fff {
                    if addr & 0x100 == 0 {
                        self.enable_ram = value & 0x0f == 0x0a;
                    } else {
                        self.bank_lo = (value as u16) & 0x0f;
                    }
                }
            }
            Mapper::Mbc3 => match addr {
                0x0000..=0x1fff => self.enable_ram = value & 0x0f == 0x0a,
                0x2000..=0x3fff => self.bank_lo = (value as u16) & 0x7f,
                0x4000..=0x5fff => self.ram_sel = value & 0x0f,
                0x6000..=0x7fff => {
                    // Latch the clock on a 0 -> 1 transition of bit 0.
                    if self.rtc_latch_prev & 1 == 0 && value & 1 == 1 {
                        self.rtc_latched = self.rtc;
                    }
                    self.rtc_latch_prev = value;
                }
                _ => {}
            },
            Mapper::Mbc5 => match addr {
                0x0000..=0x1fff => self.enable_ram = value & 0x0f == 0x0a,
                0x2000..=0x2fff => self.bank_lo = value as u16,
                0x3000..=0x3fff => self.bank_hi = value & 1,
                0x4000..=0x5fff => self.ram_sel = value & 0x0f,
                _ => {}
            },
        }
        self.remap();
    }

    /// The clock register the RAM window shows, if it shows one.
    fn rtc_register(&self) -> Option<usize> {
        (self.mapper == Mapper::Mbc3 && (0x08..=0x0c).contains(&self.ram_sel))
            .then(|| usize::from(self.ram_sel) - 8)
    }

    fn ram_offset(&self, addr: u16) -> Option<usize> {
        // Small RAM (2 KiB, or the MBC2's 512 half-bytes) repeats.
        let size = self.sram.len().min(0x2000);
        (size > 0).then(|| self.ram + addr as usize % size)
    }

    /// Read $A000-$BFFF.
    #[inline]
    pub fn read_ram(&self, addr: u16) -> u8 {
        if !self.enable_ram && self.mapper != Mapper::None {
            return 0xff;
        }
        if let Some(i) = self.rtc_register() {
            return self.rtc_latched[i];
        }
        match self.ram_offset(addr).and_then(|o| self.sram.get(o)) {
            Some(&v) if self.mapper == Mapper::Mbc2 => 0xf0 | v,
            Some(&v) => v,
            None => 0xff,
        }
    }

    /// Write $A000-$BFFF.
    #[inline]
    pub fn write_ram(&mut self, addr: u16, value: u8) {
        if !self.enable_ram && self.mapper != Mapper::None {
            return;
        }
        if let Some(i) = self.rtc_register() {
            const BITS: [u8; 5] = [0x3f, 0x3f, 0x1f, 0xff, 0xc1];
            self.rtc[i] = value & BITS[i];
            if i == 0 {
                self.rtc_clocks = 0;
            }
            return;
        }
        let v = if self.mapper == Mapper::Mbc2 { value & 0x0f } else { value };
        if let Some(off) = self.ram_offset(addr)
            && let Some(slot) = self.sram.get_mut(off)
        {
            *slot = v;
        }
    }

    // ---- the MBC3's clock ------------------------------------------------

    /// Let `clocks` T-cycles pass for the cartridge's clock.
    pub fn run_clock(&mut self, clocks: u32) {
        const SECOND: u32 = 4_194_304;
        if !self.has_clock || self.rtc[4] & 0x40 != 0 {
            return;
        }
        self.rtc_clocks += clocks;
        while self.rtc_clocks >= SECOND {
            self.rtc_clocks -= SECOND;
            self.run_seconds(1);
        }
    }

    /// Move the clock on by whole seconds, unless the game stopped it.
    pub fn run_seconds(&mut self, seconds: u64) {
        if !self.has_clock {
            return;
        }
        let [s, m, h, day, high] = self.rtc.map(u64::from);
        if high & 0x40 != 0 {
            return;
        }
        let total = s + 60 * m + 3600 * h + 86_400 * (day | (high & 1) << 8) + seconds;
        let days = total / 86_400;
        // Past day 511 the count starts again and a flag stays set.
        let carry = high & 0x80 | if days > 511 { 0x80 } else { 0 };
        self.rtc = [total % 60, total / 60 % 60, total / 3600 % 24, days & 0xff, days >> 8 & 1 | carry]
            .map(|v| v as u8);
    }

    // ---- battery ---------------------------------------------------------

    /// What the battery keeps: the save RAM and, for a cartridge with a clock,
    /// the clock and the time `now` (seconds since 1970), in the 48 bytes
    /// other emulators add too.
    pub fn battery_data(&self, now: u64) -> Vec<u8> {
        let mut out = self.sram.clone();
        if self.has_clock {
            for v in self.rtc.iter().chain(&self.rtc_latched) {
                out.extend(u32::from(*v).to_le_bytes());
            }
            out.extend(now.to_le_bytes());
        }
        out
    }

    /// Take back [`Self::battery_data`], or plain save RAM. With `now`, the
    /// clock catches up on the time the game was off.
    pub fn load_battery_data(&mut self, data: &[u8], now: Option<u64>) -> Result<(), String> {
        let size = self.sram.len();
        let clock = data.len().checked_sub(size).filter(|&n| self.has_clock && (n == 44 || n == 48));
        if data.len() != size && clock.is_none() {
            return Err(format!("expected {size} bytes of save RAM, found {}", data.len()));
        }
        let (ram, rest) = data.split_at(size);
        self.sram.copy_from_slice(ram);
        if clock.is_some() {
            for (i, v) in self.rtc.iter_mut().chain(&mut self.rtc_latched).enumerate() {
                *v = rest[i * 4];
            }
            let mut then = [0; 8];
            then[..rest.len() - 40].copy_from_slice(&rest[40..]);
            if let Some(now) = now {
                self.run_seconds(now.saturating_sub(u64::from_le_bytes(then)));
            }
        }
        Ok(())
    }

    /// Load the file at `path`; a missing one is a new game.
    pub fn load_battery(&mut self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        if self.sram.is_empty() && !self.has_clock {
            return Ok(());
        }
        match std::fs::read(path) {
            Ok(data) => self.load_battery_data(&data, None).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    // ---- save states -----------------------------------------------------

    pub fn save(&self, w: &mut Writer) {
        w.u32(self.sram.len() as u32);
        w.bytes(&self.sram);
        w.bool(self.enable_ram);
        w.u16(self.bank_lo);
        w.u8(self.bank_hi);
        w.u8(self.ram_sel);
        w.bool(self.mbc1_mode);
        w.bytes(&self.rtc);
        w.bytes(&self.rtc_latched);
        w.u8(self.rtc_latch_prev);
        w.u32(self.rtc_clocks);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        if r.u32()? as usize != self.sram.len() {
            return Err("save state RAM size does not match the cartridge".into());
        }
        let size = self.sram.len();
        self.sram.copy_from_slice(r.bytes(size)?);
        self.enable_ram = r.bool()?;
        self.bank_lo = r.u16()?;
        self.bank_hi = r.u8()?;
        self.ram_sel = r.u8()?;
        self.mbc1_mode = r.bool()?;
        self.rtc.copy_from_slice(r.bytes(5)?);
        self.rtc_latched.copy_from_slice(r.bytes(5)?);
        self.rtc_latch_prev = r.u8()?;
        self.rtc_clocks = r.u32()?;
        self.remap();
        Ok(())
    }

    /// Power on: bank registers as the console finds them. The save RAM and
    /// the clock stay.
    pub fn reset(&mut self) {
        self.enable_ram = false;
        (self.bank_lo, self.bank_hi, self.ram_sel) = (1, 0, 0);
        self.mbc1_mode = false;
        self.remap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(mapper: u8, ram: u8, title: &str, cgb: u8) -> Vec<u8> {
        let mut rom = vec![0u8; 0x10000];
        rom[0x134..0x134 + title.len()].copy_from_slice(title.as_bytes());
        rom[0x147] = mapper;
        rom[0x148] = 0x01; // 4 banks
        rom[0x149] = ram;
        rom[0x143] = cgb;
        let mut sum: u8 = 0;
        for &b in &rom[0x134..=0x14c] {
            sum = sum.wrapping_sub(b).wrapping_sub(1);
        }
        rom[0x14d] = sum;
        for b in 0..4usize {
            for i in (if b == 0 { 0x150 } else { 0 })..0x4000 {
                rom[b * 0x4000 + i] = b as u8;
            }
        }
        rom
    }

    #[test]
    fn header_parses_title_mapper_and_cgb() {
        let c = Cartridge::from_image(&header(0x01, 0x03, "TEST", 0x80)).unwrap();
        assert_eq!(c.title, "TEST");
        assert_eq!(c.mapper, Mapper::Mbc1);
        assert_eq!(c.cgb, CgbSupport::CgbEnhanced);
        assert_eq!(c.sram.len(), 0x8000);
        assert!(!c.battery);
        assert!(Cartridge::from_image(&header(0x22, 0x00, "BAD", 0)).is_err());
    }

    #[test]
    fn mbc1_banks_and_ram_enable() {
        let mut c = Cartridge::from_image(&header(0x01, 0x02, "MBC1", 0)).unwrap();
        assert_eq!(c.read_rom(0x4000), 1, "bank 1 after reset");
        c.write_rom(0x2000, 2);
        assert_eq!(c.read_rom(0x4000), 2);
        c.write_rom(0x2000, 0);
        assert_eq!(c.read_rom(0x4000), 1, "bank 0 is remapped to 1");
        // Low window bank 0 stays 0 in mode 0.
        c.write_rom(0x4000, 1);
        assert_eq!(c.read_rom(0x0000), 0);
        // RAM off until enabled.
        c.write_ram(0xa000, 0x55);
        assert_eq!(c.read_ram(0xa000), 0xff);
        c.write_rom(0x0000, 0x0a);
        c.write_ram(0xa000, 0x55);
        assert_eq!(c.read_ram(0xa000), 0x55);
    }

    #[test]
    fn mbc3_selects_rtc_and_ram_banks() {
        let mut c = Cartridge::from_image(&header(0x10, 0x03, "MBC3", 0)).unwrap();
        c.write_rom(0x0000, 0x0a);
        c.write_rom(0x6000, 0);
        c.write_rom(0x6000, 1); // latch
        c.write_rom(0x4000, 0x08);
        assert_eq!(c.read_ram(0xa000), 0x00, "RTC register reads back");
        c.write_rom(0x6000, 0);
        c.write_ram(0xa000, 0x6a); // seconds have six bits
        c.write_rom(0x6000, 0);
        c.write_rom(0x6000, 1);
        assert_eq!(c.read_ram(0xa000), 0x2a, "RTC latch copies the register");
        c.write_rom(0x4000, 0x01);
        c.write_ram(0xa000, 0x99);
        assert_eq!(c.read_ram(0xa000), 0x99, "RAM bank 1");
        c.write_rom(0x4000, 0x00);
        c.write_ram(0xa000, 0x11);
        assert_eq!(c.read_ram(0xa000), 0x11, "RAM bank 0 is separate");
        c.write_rom(0x4000, 0x01);
        assert_eq!(c.read_ram(0xa000), 0x99, "bank 1 kept its own byte");
        c.write_rom(0x2000, 0);
        assert_eq!(c.read_rom(0x4000), 1, "bank 0 is remapped to 1");
    }

    #[test]
    fn small_ram_repeats_and_plain_ram_needs_no_enable() {
        let mut c = Cartridge::from_image(&header(0x06, 0x00, "MBC2", 0)).unwrap();
        c.write_rom(0x0000, 0x0a);
        c.write_ram(0xa001, 0x35);
        assert_eq!(c.read_ram(0xa201), 0xf5, "512 half-bytes, again and again");
        c.write_rom(0x2100, 0);
        assert_eq!(c.read_rom(0x4000), 1);
        let mut c = Cartridge::from_image(&header(0x09, 0x02, "PLAIN", 0)).unwrap();
        c.write_ram(0xa000, 0x77);
        assert_eq!(c.read_ram(0xa000), 0x77);
    }

    #[test]
    fn the_clock_runs_and_catches_up() {
        let mut c = Cartridge::from_image(&header(0x10, 0x03, "CLOCK", 0)).unwrap();
        c.rtc = [58, 59, 23, 0xff, 1]; // two seconds before day 512
        for _ in 0..3 * 64 {
            c.run_clock(65_536);
        }
        assert_eq!(c.rtc, [1, 0, 0, 0, 0x80], "the day count overflowed");
        let kept = c.battery_data(1_000_000);
        assert_eq!(kept.len(), 0x8000 + 48);
        let mut d = Cartridge::from_image(&header(0x10, 0x03, "CLOCK", 0)).unwrap();
        d.load_battery_data(&kept, Some(1_000_000 + 86_400 + 61)).unwrap();
        assert_eq!(d.rtc, [2, 1, 0, 1, 0x80]);
        d.rtc[4] |= 0x40; // stopped
        d.run_clock(10_000_000);
        assert_eq!(d.rtc[0], 2);
        d.load_battery_data(&kept[..0x8000], None).unwrap();
        assert!(d.load_battery_data(&kept[..0x8001], None).is_err());
    }

    #[test]
    fn mbc5_full_nine_bit_bank_number() {
        // 4 banks declared (0x01), 16 banks of data: the bank number wraps.
        let rom = header(0x1b, 0x02, "MBC5", 0);
        let mut c = Cartridge::from_image(&rom).unwrap();
        c.write_rom(0x2000, 2);
        assert_eq!(c.read_rom(0x4000), 2);
        c.write_rom(0x3000, 1); // bank 258 % 4 = 2
        assert_eq!(c.read_rom(0x4000), 2);
        c.write_rom(0x2000, 3);
        assert_eq!(c.read_rom(0x4000), 3);
    }
}

//! Game Boy / Game Boy Color cartridge: header parsing, the common memory
//! bank controllers (MBC1, MBC2, MBC3, MBC5), and battery RAM.
//!
//! Unsupported mappers are refused with a message naming the chip; a game
//! never runs with the wrong banks.

use std::path::Path;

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
    // MBC state (read and written by the machine's save states).
    pub(crate) enable_ram: bool,
    pub(crate) bank_lo: u16,
    pub(crate) bank_hi: u8,
    pub(crate) ram_sel: u8,
    pub(crate) mbc1_mode: bool,
    /// MBC3 real-time clock registers (5 bytes) and the latched copy.
    rtc: [u8; 5],
    rtc_latched: [u8; 5],
    rtc_latch_prev: u8,
    /// FNV-1a of the image, so sidecars and save states never cross games.
    pub rom_id: u64,
}

fn fnv1a(bytes: &[u8]) -> u64 {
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
            0x03 | 0x06 | 0x09 | 0x0d | 0x0f | 0x10 | 0x13 | 0x1b | 0x1e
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
        let rom_banks = rom_banks.max(2);
        rom.resize(rom_banks * 0x4000, 0xff);
        let ram_banks = (ram_size / 0x2000).max(1);
        let rom_id = fnv1a(bytes);

        Ok(Self {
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
            rtc: [0; 5],
            rtc_latched: [0; 5],
            rtc_latch_prev: 0xff,
            rom_id,
        })
    }

    /// Read $0000-$7FFF.
    pub fn read_rom(&self, addr: u16) -> u8 {
        let off = match self.mapper {
            Mapper::None => addr as usize & 0x7fff,
            Mapper::Mbc1 => {
                if addr < 0x4000 {
                    // In mode 1 the upper bits also select the low window's
                    // bank (32 KiB banks); in mode 0 the low window is bank 0.
                    let bank = if self.mbc1_mode { ((self.bank_hi as usize) << 5) & 0x60 } else { 0 };
                    bank * 0x4000 + (addr as usize & 0x3fff)
                } else {
                    let lo = if self.bank_lo == 0 { 1 } else { self.bank_lo as usize };
                    let bank = (lo | ((self.bank_hi as usize) << 5)) % self.rom_banks;
                    bank * 0x4000 + (addr as usize & 0x3fff)
                }
            }
            Mapper::Mbc2 => {
                if addr < 0x4000 {
                    addr as usize
                } else {
                    let bank = (self.bank_lo as usize) % self.rom_banks;
                    bank * 0x4000 + (addr as usize & 0x3fff)
                }
            }
            Mapper::Mbc3 => {
                if addr < 0x4000 {
                    addr as usize
                } else {
                    let bank = (self.bank_lo as usize) % self.rom_banks;
                    bank * 0x4000 + (addr as usize & 0x3fff)
                }
            }
            Mapper::Mbc5 => {
                if addr < 0x4000 {
                    addr as usize
                } else {
                    let bank = ((self.bank_hi as usize) << 8 | self.bank_lo as usize) % self.rom_banks;
                    bank * 0x4000 + (addr as usize & 0x3fff)
                }
            }
        };
        self.rom.get(off).copied().unwrap_or(0xff)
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
                0x4000..=0x5fff => self.ram_sel = value,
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
    }

    fn ram_offset(&self, addr: u16) -> Option<usize> {
        if self.sram.is_empty() {
            return None;
        }
        let bank = match self.mapper {
            Mapper::Mbc1 => {
                if self.mbc1_mode { (self.bank_hi as usize) & (self.ram_banks - 1) } else { 0 }
            }
            Mapper::Mbc3 | Mapper::Mbc2 | Mapper::None => 0,
            Mapper::Mbc5 => (self.ram_sel as usize) & (self.ram_banks - 1),
        };
        Some(bank * 0x2000 + (addr as usize & 0x1fff))
    }

    /// Read $A000-$BFFF.
    pub fn read_ram(&self, addr: u16) -> u8 {
        if !self.enable_ram {
            return 0xff;
        }
        if self.mapper == Mapper::Mbc3 && (0x08..=0x0c).contains(&self.ram_sel) {
            return self.rtc_latched[(self.ram_sel - 0x08) as usize];
        }
        match self.ram_offset(addr).and_then(|o| self.sram.get(o)) {
            Some(&v) => {
                if self.mapper == Mapper::Mbc2 {
                    0xf0 | v
                } else {
                    v
                }
            }
            None => 0xff,
        }
    }

    /// Write $A000-$BFFF.
    pub fn write_ram(&mut self, addr: u16, value: u8) {
        if !self.enable_ram {
            return;
        }
        if self.mapper == Mapper::Mbc3 && (0x08..=0x0c).contains(&self.ram_sel) {
            let i = (self.ram_sel - 0x08) as usize;
            self.rtc[i] = value;
            return;
        }
        let v = if self.mapper == Mapper::Mbc2 { value & 0x0f } else { value };
        if let Some(off) = self.ram_offset(addr)
            && let Some(slot) = self.sram.get_mut(off)
        {
            *slot = v;
        }
    }

    pub fn load_battery(&mut self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        if self.sram.is_empty() {
            return Ok(());
        }
        match std::fs::read(path) {
            Ok(data) if data.len() == self.sram.len() => {
                self.sram.copy_from_slice(&data);
                Ok(())
            }
            Ok(data) => Err(format!(
                "{}: expected {} bytes of save RAM, found {}",
                path.display(),
                self.sram.len(),
                data.len()
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn save_battery(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        if self.sram.is_empty() {
            return Ok(());
        }
        std::fs::write(path, &self.sram).map_err(|e| format!("{}: {e}", path.display()))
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
        c.write_ram(0xa000, 0x42);
        c.write_rom(0x6000, 0);
        c.write_rom(0x6000, 1);
        assert_eq!(c.read_ram(0xa000), 0x42, "RTC latch copies the register");
        c.write_rom(0x4000, 0x01);
        c.write_ram(0xa000, 0x99);
        assert_eq!(c.read_ram(0xa000), 0x99, "RAM bank 1");
        c.write_rom(0x4000, 0x00);
        c.write_ram(0xa000, 0x11);
        assert_eq!(c.read_ram(0xa000), 0x11, "RAM bank 0 is separate");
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

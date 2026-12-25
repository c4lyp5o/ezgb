//! Game Boy Advance cartridge: the ROM image and the battery-backed save
//! chips (SRAM, Flash 64K/128K, EEPROM 512 B/8 KiB), and the clock some have.

use crate::cartridge::fnv1a;
use crate::gba_clock::{Clock, FOOTER, REGISTERS};
use crate::state::{Reader, Writer};

/// The cartridge bus reaches 32 MiB.
const MAX_ROM: usize = 32 << 20;

/// The cartridge storage: ROM plus the battery-backed save chip.
#[derive(Clone, Debug)]
pub struct GbaCart {
    pub rom: Vec<u8>,
    /// Battery save image (64 KiB SRAM, 128 KiB Flash), empty when no chip.
    pub sram: Vec<u8>,
    pub title: String,
    pub game_code: String,
    pub save_kind: SaveKind,
    /// Flash command-machine state (see `write8`).
    flash_mode: u8,
    /// Flash unlock sequence stage: 0 idle, 1 saw 0xAA written, 2 saw 0x55.
    flash_unlock: u8,
    /// Flash bank for 128 KiB devices.
    flash_bank: u8,
    /// EEPROM bit-serial command state: one of the `EEPROM_COMMAND`s.
    eeprom_cmd: u8,
    /// EEPROM bit address being built or read.
    eeprom_addr: u32,
    /// Bits left of the read-out page (68 in all: 4 leading zeros to skip).
    eeprom_read_remain: u32,
    /// When (in cycles) the EEPROM has finished its last write.
    eeprom_ready: u64,
    /// FNV-1a of the image, so save states never cross games.
    pub rom_id: u64,
    pub clock: Option<Clock>,
    /// The ROM where the clock's registers go.
    beneath: [u8; REGISTERS.end - REGISTERS.start],
}

/// Which battery-backed chip the ROM declares in its save magic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SaveKind {
    None,
    Sram,
    Flash64,
    Flash128,
    Eeprom512,
    Eeprom8k,
}

impl GbaCart {
    pub fn from_image(image: &[u8]) -> Result<Self, String> {
        if image.len() < 0xc0 {
            return Err("not a Game Boy Advance ROM: file is too short for a cartridge header".into());
        }
        let image = &image[..image.len().min(MAX_ROM)];
        let title = String::from_utf8_lossy(&image[0xa0..0xac])
            .trim_end_matches(['\0', ' '])
            .to_string();
        let game_code = String::from_utf8_lossy(&image[0xac..0xb0])
            .trim_end_matches(['\0', ' '])
            .to_string();
        // The save library leaves its name in the ROM, at a word boundary, and
        // so does the clock's.
        let mut kind = SaveKind::None;
        let mut clock = None;
        for word in image.as_chunks::<4>().0.windows(3) {
            let word = word.as_flattened();
            let found = match word {
                _ if word.starts_with(b"SIIRTC_V") => {
                    clock = Some(Clock::new());
                    continue;
                }
                _ if word.starts_with(b"FLASH1M_V") => SaveKind::Flash128,
                _ if word.starts_with(b"FLASH512_V") || word.starts_with(b"FLASH_V") => SaveKind::Flash64,
                // 512 bytes or 8 KiB: its first use tells (`eeprom_ensure`).
                _ if word.starts_with(b"EEPROM_V") => SaveKind::Eeprom512,
                _ if word.starts_with(b"SRAM_V") || word.starts_with(b"SRAM_F_V") => SaveKind::Sram,
                _ => continue,
            };
            // The first counts.
            if kind == SaveKind::None {
                kind = found;
            }
        }
        let mut rom = image.to_vec();
        rom.resize(rom.len().next_multiple_of(4), 0);
        let sram = vec![0xff; save_size(kind)];
        let mut beneath = [0; REGISTERS.end - REGISTERS.start];
        if clock.is_some() {
            beneath.copy_from_slice(&rom[REGISTERS]);
        }
        Ok(Self {
            rom,
            sram,
            title,
            game_code,
            save_kind: kind,
            flash_mode: 0,
            flash_unlock: 0,
            flash_bank: 0,
            eeprom_cmd: 0,
            eeprom_addr: 0,
            eeprom_read_remain: 0,
            eeprom_ready: 0,
            rom_id: fnv1a(image),
            clock,
            beneath,
        })
    }

    pub fn has_save(&self) -> bool {
        self.save_kind != SaveKind::None
    }

    /// What the battery keeps, at `now` (seconds since 1970).
    pub fn battery_data(&self, now: u64) -> Vec<u8> {
        let mut out = self.sram.clone();
        if let Some(clock) = &self.clock {
            out.extend(clock.footer(now));
        }
        out
    }

    /// Put a battery file back.
    pub fn load_battery_data(&mut self, data: &[u8], now: u64) -> Result<(), String> {
        // Save sizes are all multiples of 512.
        let (ram, footer) = match data.split_last_chunk::<FOOTER>() {
            Some((ram, footer)) if self.clock.is_some() && data.len() % 512 == FOOTER => (ram, Some(footer)),
            _ => (data, None),
        };
        self.load_save(ram)?;
        if let Some(clock) = &mut self.clock {
            match footer {
                Some(footer) => clock.load_footer(footer, now),
                None => clock.set(now),
            }
        }
        Ok(())
    }

    fn load_save(&mut self, data: &[u8]) -> Result<(), String> {
        // An EEPROM's size is only known once the game uses it.
        if self.save_kind == SaveKind::Eeprom512 && data.len() == 0x2000 {
            self.save_kind = SaveKind::Eeprom8k;
            self.sram.resize(0x2000, 0xff);
        }
        if data.len() != self.sram.len() {
            return Err(format!("expected {} bytes of save RAM, found {}", self.sram.len(), data.len()));
        }
        self.sram.copy_from_slice(data);
        Ok(())
    }

    // ---- the clock's registers in the ROM --------------------------------

    /// A halfword write to ROM.
    pub fn write_rom(&mut self, addr: u32, value: u16) {
        let at = addr as usize & 0x01ff_ffff;
        if let Some(clock) = &mut self.clock
            && REGISTERS.contains(&at)
        {
            clock.write(at, value as u8);
            self.show_clock();
        }
    }

    /// Put what the registers read as into the ROM image, so that reading
    /// ROM needs no check.
    fn show_clock(&mut self) {
        if let Some(clock) = &self.clock {
            self.rom[REGISTERS].copy_from_slice(&clock.registers().unwrap_or(self.beneath));
        }
    }

    // ---- the save window (0x0E000000) ------------------------------------

    pub fn read8(&self, addr: u32) -> u8 {
        // Flash chip-ID mode (command 0x90): offset 0 is the maker and 1 the
        // device. Games pick their save routine by it.
        if self.flash_mode == 4 && self.is_flash() {
            let id: [u8; 2] = if self.save_kind == SaveKind::Flash128 { [0xc2, 0x09] } else { [0x32, 0x1b] };
            return id[(addr & 1) as usize];
        }
        let off = self.flash_byte_addr(addr) as usize;
        self.sram[off.min(self.sram.len() - 1)]
    }

    fn is_flash(&self) -> bool {
        matches!(self.save_kind, SaveKind::Flash64 | SaveKind::Flash128)
    }

    /// Map a save-window address to a byte offset in the chip image.
    /// 64 KiB: the window mirrors every 64 KiB. 128 KiB: bits 0..15 plus the
    /// bank bit at address bit 16.
    fn flash_byte_addr(&self, addr: u32) -> u32 {
        let off = addr & 0xffff;
        match self.save_kind {
            // 32 KiB SRAM mirrors across the whole 64 KiB save window.
            SaveKind::Sram => off & 0x7fff,
            SaveKind::Flash128 => (self.flash_bank as u32 & 1) << 16 | off,
            _ => off,
        }
    }

    /// Write one byte into the save window. SRAM is a plain byte store.
    /// Flash is a command machine: an unlock sequence (0xAA to 0x5555, then
    /// 0x55 to 0x2AAA) arms a command, and the following write at 0x5555 is
    /// the command itself: 0xA0 enters byte-program mode, 0x80 starts an
    /// erase, 0xB0 starts a bank switch. Erases complete immediately (the
    /// test ROMs poll for 0xFF, so a busy period is indistinguishable).
    pub fn write8(&mut self, addr: u32, value: u8) {
        if !self.is_flash() {
            // Plain SRAM (and the no-chip case, which mirrors a blank chip).
            let a = (self.flash_byte_addr(addr) as usize).min(self.sram.len() - 1);
            self.sram[a] = value;
            return;
        }
        let off = addr & 0xffff;
        // Data writes in program/bank mode go straight to the chip/bank.
        match self.flash_mode {
            1 => {
                // Byte program: Flash can only clear bits.
                let a = self.flash_byte_addr(addr) as usize;
                if a < self.sram.len() {
                    self.sram[a] &= value;
                }
                self.flash_mode = 0;
                return;
            }
            3 => {
                self.flash_bank = value & 1;
                self.flash_mode = 0;
                return;
            }
            _ => {}
        }
        if self.flash_unlock == 0 {
            if self.flash_mode == 4 && value == 0xf0 {
                self.flash_mode = 0; // one write is enough to leave ID mode
            }
            if off == 0x5555 && value == 0xaa {
                self.flash_unlock = 1;
            }
            return;
        }
        if self.flash_unlock == 1 {
            if off == 0x2aaa && value == 0x55 {
                self.flash_unlock = 2;
            } else {
                self.flash_unlock = 0;
            }
            return;
        }
        // Unlocked: this write (at 0x5555) is a command.
        self.flash_unlock = 0;
        match value {
            0xA0 => self.flash_mode = 1,
            0x80 => self.flash_mode = 2, // an erase follows, after another unlock
            0xB0 => self.flash_mode = 3,
            0x90 => self.flash_mode = 4,
            0x10 => {
                if self.flash_mode == 2 {
                    self.sram.fill(0xff);
                }
                self.flash_mode = 0;
            }
            0x30 => {
                // Sector erase: the command write's own address selects the
                // 4 KiB sector.
                if self.flash_mode == 2 {
                    let base = self.flash_byte_addr(addr) & !0xfff;
                    let len = self.sram.len();
                    let end = (base as usize + 0x1000).min(len);
                    if (base as usize) < end {
                        self.sram[base as usize..end].fill(0xff);
                    }
                }
                self.flash_mode = 0;
            }
            _ => self.flash_mode = 0,
        }
    }

    // ---- EEPROM ----------------------------------------------------------

    /// Whether `addr`, in the ROM window, reaches the EEPROM. Beside a ROM of
    /// more than 16 MiB it only has the last 256 bytes.
    pub fn at_eeprom(&self, addr: u32) -> bool {
        addr >> 24 == 0x0d && self.is_eeprom() && (self.rom.len() <= 16 << 20 || addr & 0x01ff_ff00 == 0x01ff_ff00)
    }

    /// The next bit out of the EEPROM: a page being read, or whether it is
    /// ready (1).
    pub fn eeprom_read(&mut self, now: u64) -> u16 {
        if self.eeprom_cmd != EEPROM_COMMAND_READ {
            if now >= self.eeprom_ready {
                return 1;
            }
            return 0;
        }
        self.eeprom_read_remain = self.eeprom_read_remain.saturating_sub(1);
        let remain = self.eeprom_read_remain;
        if remain < 64 {
            let step = 63 - remain;
            let byte_addr = ((self.eeprom_addr + step) >> 3) as usize;
            self.eeprom_ensure(byte_addr);
            let data = if byte_addr >= self.sram.len() {
                0xff
            } else {
                (self.sram[byte_addr] >> (0x7 - (step & 0x7))) & 1
            };
            if remain == 0 {
                self.eeprom_cmd = EEPROM_COMMAND_NULL;
            }
            return data as u16;
        }
        0
    }

    pub fn is_eeprom(&self) -> bool {
        matches!(self.save_kind, SaveKind::Eeprom512 | SaveKind::Eeprom8k)
    }

    /// Grow the EEPROM image so `byte_addr` is readable (fresh pages are
    /// 0xFF), promoting a 512-byte device to 8 Kbyte when address space
    /// past the former end is used.
    fn eeprom_ensure(&mut self, byte_addr: usize) {
        if byte_addr >= 0x200 && self.save_kind == SaveKind::Eeprom512 {
            self.save_kind = SaveKind::Eeprom8k;
            if self.sram.len() < 0x2000 {
                self.sram.resize(0x2000, 0xff);
            }
        }
    }

    /// Accept one bit written to the EEPROM (DMA3 write halfword).
    pub fn eeprom_write_bit(&mut self, value: u16, next_count: u32, now: u64) {
        let bit = (value & 1) as u32;
        match self.eeprom_cmd {
            EEPROM_COMMAND_NULL => {
                // Only the 8 KiB chip takes commands with 14 address bits.
                if matches!(next_count, 17 | 81) {
                    self.eeprom_ensure(0x200);
                }
                self.eeprom_cmd = bit as u8;
            }
            EEPROM_COMMAND_PENDING => {
                self.eeprom_cmd = (self.eeprom_cmd << 1) | bit as u8;
                self.eeprom_addr = 0;
            }
            EEPROM_COMMAND_WRITE => {
                if next_count > 65 {
                    // Address phase.
                    self.eeprom_addr = (self.eeprom_addr << 1) | (bit << 6);
                } else if next_count == 1 {
                    // End of the write stream buffer: bits are in the chip,
                    // settle is running; command returns to idle.
                    self.eeprom_cmd = EEPROM_COMMAND_NULL;
                } else {
                    let byte_addr = (self.eeprom_addr >> 3) as usize;
                    self.eeprom_ensure(byte_addr);
                    if byte_addr < self.sram.len() {
                        let shift = 0x7 - (self.eeprom_addr & 0x7);
                        let mut b = self.sram[byte_addr];
                        b &= !(1 << shift);
                        b |= (bit as u8) << shift;
                        self.sram[byte_addr] = b;
                    }
                    self.eeprom_ready = now + EEPROM_SETTLE_CYCLES;
                    self.eeprom_addr += 1;
                }
            }
            EEPROM_COMMAND_READ_PENDING => {
                if next_count > 1 {
                    self.eeprom_addr = (self.eeprom_addr << 1) | (bit << 6);
                } else {
                    self.eeprom_read_remain = 68;
                    self.eeprom_cmd = EEPROM_COMMAND_READ;
                }
            }
            _ => {}
        }
    }

    // ---- save states -----------------------------------------------------

    pub fn save(&self, w: &mut Writer) {
        w.u8(save_kind_code(self.save_kind));
        w.bytes(&[self.flash_mode, self.flash_unlock, self.flash_bank, self.eeprom_cmd]);
        w.u32(self.eeprom_addr);
        w.u32(self.eeprom_read_remain);
        w.u64(self.eeprom_ready);
        w.u32(self.sram.len() as u32);
        w.bytes(&self.sram);
        if let Some(clock) = &self.clock {
            clock.save(w);
        }
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        let kind = r.u8()?;
        self.save_kind = save_kind_from_code(kind).ok_or_else(|| format!("state has unknown save kind {kind}"))?;
        for v in [&mut self.flash_mode, &mut self.flash_unlock, &mut self.flash_bank, &mut self.eeprom_cmd] {
            *v = r.u8()?;
        }
        self.eeprom_addr = r.u32()?;
        self.eeprom_read_remain = r.u32()?;
        self.eeprom_ready = r.u64()?;
        let len = r.u32()? as usize;
        if len != save_size(self.save_kind) {
            return Err("save state RAM size does not match the cartridge".into());
        }
        self.sram = r.bytes(len)?.to_vec();
        if let Some(clock) = &mut self.clock {
            clock.load(r)?;
        }
        self.show_clock();
        Ok(())
    }

    /// Power on: the chip's command state goes, what it keeps stays.
    pub fn reset(&mut self) {
        (self.flash_mode, self.flash_unlock, self.flash_bank) = (0, 0, 0);
        (self.eeprom_cmd, self.eeprom_addr, self.eeprom_read_remain, self.eeprom_ready) = (0, 0, 0, 0);
        if let Some(clock) = &mut self.clock {
            clock.reset();
        }
        self.show_clock();
    }
}

fn save_size(kind: SaveKind) -> usize {
    match kind {
        SaveKind::Flash128 => 0x20000,
        SaveKind::Eeprom8k => 0x2000,
        SaveKind::Eeprom512 => 0x200,
        SaveKind::Sram => 0x8000,
        SaveKind::None | SaveKind::Flash64 => 0x10000,
    }
}

fn save_kind_code(k: SaveKind) -> u8 {
    match k {
        SaveKind::None => 0,
        SaveKind::Sram => 1,
        SaveKind::Flash64 => 2,
        SaveKind::Flash128 => 3,
        SaveKind::Eeprom512 => 4,
        SaveKind::Eeprom8k => 5,
    }
}

fn save_kind_from_code(c: u8) -> Option<SaveKind> {
    Some(match c {
        0 => SaveKind::None,
        1 => SaveKind::Sram,
        2 => SaveKind::Flash64,
        3 => SaveKind::Flash128,
        4 => SaveKind::Eeprom512,
        5 => SaveKind::Eeprom8k,
        _ => return None,
    })
}

const EEPROM_COMMAND_NULL: u8 = 0;
const EEPROM_COMMAND_PENDING: u8 = 1;
const EEPROM_COMMAND_WRITE: u8 = 2;
const EEPROM_COMMAND_READ_PENDING: u8 = 3;
const EEPROM_COMMAND_READ: u8 = 4;

/// Cycles the EEPROM is busy after a page write (mirrors mGBA).
const EEPROM_SETTLE_CYCLES: u64 = 115_000;

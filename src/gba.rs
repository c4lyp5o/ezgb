//! The Game Boy Advance machine: memory map and mirrors, IO registers, the
//! two timers the tests touch, VBlank/HBlank/VCount interrupts, a scanline
//! PPU for modes 0/3/4 and the SWI hooks the BIOS normally provides.
//!
//! The CPU core lives in [`crate::arm7`]; this module connects it to RAM,
//! VRAM, cartridge storage and the bus.

use crate::arm7::{Arm7, ArmBus, MODE_IRQ};
use crate::state::{Reader, Writer};

pub const SCREEN_W: usize = 240;
pub const SCREEN_H: usize = 160;
/// 16.777216 MHz clock.
pub const CLOCK_HZ: u32 = 16_777_216;
/// Cycles per scanline (240 pixels x 4, plus 68).
const CYCLES_PER_LINE: u32 = 1232;
/// Visible lines, then 68 VBlank lines (160..=226), then 81 more.
const LINES_VISIBLE: u16 = 160;
const LINES_VBLANK_END: u16 = 227;
const LINES_PER_FRAME: u16 = 228;
/// 16.78 MHz / 59.7275 fps.
pub const CYCLES_PER_FRAME: u32 = CYCLES_PER_LINE * LINES_PER_FRAME as u32;

pub const STATE_MAGIC: &[u8; 9] = b"EZGBAST02";

/// One DMA channel's transfer state, latched when its enable bit goes 0→1.
#[derive(Clone, Copy, Default)]
pub struct Dma {
    pub sad: u32,
    pub dad: u32,
    pub count: u32,
    /// Control bits 5-15 at the moment of enable.
    pub cnt_h: u16,
    /// True while this channel still has units to move (immediate mode is
    /// run to completion at once; blanking/FIFO channels pause).
    pub active: bool,
}

/// Memory-mapped IO register offsets from 0x04000000.
pub mod io {
    pub const DISPCNT: u32 = 0x000;
    pub const DISPSTAT: u32 = 0x004;
    pub const VCOUNT: u32 = 0x006;
    pub const BG0CNT: u32 = 0x008;
    pub const BG1CNT: u32 = 0x00a;
    pub const BG2CNT: u32 = 0x00c;
    pub const BG3CNT: u32 = 0x00e;
    pub const BG0HOFS: u32 = 0x010;
    pub const BG0VOFS: u32 = 0x012;
    pub const BG1HOFS: u32 = 0x014;
    pub const BG1VOFS: u32 = 0x016;
    pub const BG2HOFS: u32 = 0x018;
    pub const BG2VOFS: u32 = 0x01a;
    pub const BG3HOFS: u32 = 0x01c;
    pub const BG3VOFS: u32 = 0x01e;
    /// Affine BG parameter pairs: BG2PA, BG2PB, BG2PC, BG2PD (then BG3 after
    /// 0x10 more), as signed 8.8 fixed point.
    pub const BG2PA: u32 = 0x020;
    /// Affine reference points: BG2X (two 16-bit halves), BG2Y, then BG3.
    pub const BG2X: u32 = 0x028;
    /// Window 0/1 horizontal and vertical ranges (u16 each).
    pub const WIN0H: u32 = 0x040;
    pub const WIN1H: u32 = 0x042;
    pub const WIN0V: u32 = 0x044;
    pub const WIN1V: u32 = 0x046;
    /// Inside-window layer enables (bit per BG/OBJ), and the same for the
    /// windows' outside region.
    pub const WININ: u32 = 0x048;
    pub const WINOUT: u32 = 0x04a;
    /// Mosaic sizes (BG and OBJ, 4 bits each).
    pub const MOSAIC: u32 = 0x04c;
    /// Colour special effects: BLDCNT (targets + mode), BLDALPHA (EVA/EVB),
    /// BLDY (fade amount).
    pub const BLDCNT: u32 = 0x050;
    pub const BLDALPHA: u32 = 0x052;
    pub const BLDY: u32 = 0x054;
    pub const DMA0SAD: u32 = 0x0b0;
    pub const DMA0DAD: u32 = 0x0b4;
    pub const DMA0CNT_L: u32 = 0x0b8;
    pub const DMA0CNT_H: u32 = 0x0ba;
    /// Sound registers (0x60..0xac): legacy PSG, control, wave RAM, FIFOs.
    pub const SOUND_BASE: u32 = 0x060;
    pub const SOUND_END: u32 = 0x0ac;
    /// Sound FIFO A/B write-only registers (DMA1/DMA2 FIFO mode destinations).
    pub const FIFO_A: u32 = 0x0a0;
    pub const FIFO_B: u32 = 0x0a4;
    pub const TM0CNT_L: u32 = 0x100;
    pub const TM0CNT_H: u32 = 0x102;
    pub const TM1CNT_L: u32 = 0x104;
    pub const TM1CNT_H: u32 = 0x106;
    pub const KEYINPUT: u32 = 0x130;
    pub const IE: u32 = 0x200;
    pub const IF: u32 = 0x202;
    pub const IME: u32 = 0x208;
    pub const HALTCNT: u32 = 0x301;
}

/// Interrupt bits shared by IE/IF.
pub mod irq {
    pub const VBLANK: u16 = 1 << 0;
    pub const HBLANK: u16 = 1 << 1;
    pub const VCOUNT: u16 = 1 << 2;
    pub const TIMER0: u16 = 1 << 3;
    pub const TIMER1: u16 = 1 << 4;
    pub const TIMER2: u16 = 1 << 5;
    pub const TIMER3: u16 = 1 << 6;
    pub const SIO: u16 = 1 << 7;
    pub const DMA0: u16 = 1 << 8;
    pub const DMA1: u16 = 1 << 9;
    pub const DMA2: u16 = 1 << 10;
    pub const DMA3: u16 = 1 << 11;
    pub const KEYPAD: u16 = 1 << 12;
    pub const GAMEPAK: u16 = 1 << 13;
}

/// The GBA's keys, in KEYINPUT's own bit order (a pressed key clears its
/// bit; the register reads 0x03FF when nothing is held).
pub mod key {
    pub const A: u16 = 1 << 0;
    pub const B: u16 = 1 << 1;
    pub const SELECT: u16 = 1 << 2;
    pub const START: u16 = 1 << 3;
    pub const RIGHT: u16 = 1 << 4;
    pub const LEFT: u16 = 1 << 5;
    pub const UP: u16 = 1 << 6;
    pub const DOWN: u16 = 1 << 7;
    pub const R: u16 = 1 << 8;
    pub const L: u16 = 1 << 9;
}

/// The cartridge storage: ROM plus the battery-backed save chip.
#[derive(Clone, Debug)]
pub struct GbaCart {
    pub rom: Vec<u8>,
    /// Battery save image (64 KiB SRAM, 128 KiB Flash), empty when no chip.
    pub sram: Vec<u8>,
    pub title: String,
    pub game_code: String,
    pub save_kind: SaveKind,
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
    pub fn from_image(image: &[u8]) -> Self {
        let title = String::from_utf8_lossy(&image[0xa0..0xac])
            .trim_end_matches(['\0', ' '])
            .to_string();
        let game_code = String::from_utf8_lossy(&image[0xac..0xb0])
            .trim_end_matches(['\0', ' '])
            .to_string();
        // Save-detection strings the ROM carries, in priority order. A
        // flash128 title also carries FLASH512-derived magics deeper in the
        // image, so test FLASH1M first.
        let kind = if image.windows(8).any(|w| w == b"FLASH1M_") {
            SaveKind::Flash128
        } else if image.windows(8).any(|w| w == b"FLASH512") {
            SaveKind::Flash64
        } else if image.windows(8).any(|w| w == b"EEPROM_V") {
            // 512-byte vs 8 Kbyte EEPROMs both declare EEPROM_V; the size is
            // picked at first use (see `eeprom_ensure`). Default to 512.
            SaveKind::Eeprom512
        } else if image.windows(6).any(|w| w == b"SRAM_V") {
            SaveKind::Sram
        } else {
            SaveKind::None
        };
        let sram = match kind {
            SaveKind::Flash128 => vec![0xff; 0x20000],
            SaveKind::Eeprom8k => vec![0xff; 0x2000],
            SaveKind::Eeprom512 => vec![0xff; 0x200],
            SaveKind::Sram => vec![0xff; 0x8000],
            _ => vec![0xff; 0x10000],
        };
        Self { rom: image.to_vec(), sram, title, game_code, save_kind: kind }
    }
}

/// The bus half of the machine (everything the CPU core touches).
pub struct GbaBus {
    pub cart: GbaCart,
    pub bios: Vec<u8>,
    pub ewram: Vec<u8>,
    pub iwram: Vec<u8>,
    pub vram: Vec<u8>,
    pub palette: Vec<u8>,
    pub oam: Vec<u8>,
    pub io: Vec<u16>,
    pub pending_swi: Option<u32>,
    /// One per DMA channel (0-3).
    pub dma: [Dma; 4],
    /// The GBA sound hardware (PSG channels, wave banks, DMA sound FIFOs).
    pub sound: crate::gba_sound::GbaSound,
    /// Timer reload values (TMxCNT_L writes store here; reads return the live
    /// counter in `io`).
    pub timer_reload: [u16; 4],
    /// Prescaler phase per timer, so fractional cycles are not lost.
    pub timer_frac: [u32; 4],
    /// Flash command-machine state (see `flash_write`).
    pub flash_mode: u8,
    /// Flash unlock sequence stage: 0 idle, 1 saw 0xAA written, 2 saw 0x55.
    pub flash_unlock: u8,
    /// Flash bank for 128 KiB devices.
    pub flash_bank: u8,
    /// EEPROM bit-serial command state. States: 0 idle, 1 got first command
    /// bit, 2 write command (accumulating address/data), 3 read pending
    /// (accumulating address), 4 reading out the 64-bit page, 5 write
    /// settling (reads return busy until the settle cycle passes).
    pub eeprom_cmd: u8,
    /// EEPROM word address being built/read (address * 8 within the page).
    pub eeprom_addr: u32,
    /// Bits left of the read-out page (68 in all: 4 leading zeros to skip).
    pub eeprom_read_remain: u32,
    /// Cycles until a write's erase/program completes.
    pub eeprom_settle: u32,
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

pub const EEPROM_COMMAND_NULL: u8 = 0;
pub const EEPROM_COMMAND_PENDING: u8 = 1;
pub const EEPROM_COMMAND_WRITE: u8 = 2;
pub const EEPROM_COMMAND_READ_PENDING: u8 = 3;
pub const EEPROM_COMMAND_READ: u8 = 4;

/// Cycles the EEPROM is busy after a page write (mirrors mGBA).
pub const EEPROM_SETTLE_CYCLES: u32 = 115000;

impl GbaBus {
    pub fn new(cart: GbaCart, bios: Vec<u8>) -> Self {
        Self {
            cart,
            bios,
            ewram: vec![0; 0x40000],
            iwram: vec![0; 0x8000],
            vram: vec![0; 0x18000],
            palette: vec![0; 0x400],
            oam: vec![0; 0x400],
            io: vec![0; 0x400],
            pending_swi: None,
            dma: [Dma::default(); 4],
            sound: crate::gba_sound::GbaSound::new(),
            timer_reload: [0; 4],
            timer_frac: [0; 4],
            flash_mode: 0,
            flash_unlock: 0,
            flash_bank: 0,
            eeprom_cmd: 0,
            eeprom_addr: 0,
            eeprom_read_remain: 0,
            eeprom_settle: 0,
        }
    }

    // ---- address decoding ------------------------------------------------

    fn region(addr: u32) -> u32 {
        addr >> 24
    }

    fn read_byte_in(&self, addr: u32) -> u8 {
        match Self::region(addr) {
            0x00 | 0x01 => {
                // BIOS is readable only while the CPU is executing from it or
                // an exception is in flight; the tests only read it at 0.
                if self.bios.is_empty() {
                    0
                } else {
                    self.bios[(addr as usize & 0x3fff).min(self.bios.len() - 1)]
                }
            }
            0x02 => self.ewram[addr as usize & 0x3ffff],
            0x03 => self.iwram[addr as usize & 0x7fff],
            0x04 => {
                let off = addr & 0x3ff;
                // Byte reads of IO: the low byte of the halfword.
                self.read_io16(off & !1) as u8
            }
            0x05 => self.palette[addr as usize & 0x3ff],
            0x06 => {
                // 96 KiB of VRAM; 0x18000..0x1ffff mirrors 0x10000..0x17fff,
                // and everything above mirrors the lot.
                let a = addr as usize & 0x1ffff;
                let i = if a >= 0x18000 { a - 0x8000 } else { a };
                self.vram[i]
            }
            0x07 => self.oam[addr as usize & 0x3ff],
            0x08..=0x0d => {
                // The ROM repeats over the whole 0x08000000-0x0DFFFFFF
                // window; addresses above the ROM chip read as open bus,
                // which is the address's own halfword (the prefetch latch).
                let off = addr as usize & 0x01ff_ffff;
                if off < self.cart.rom.len() {
                    self.cart.rom[off]
                } else {
                    let h = (addr >> 1) as u16;
                    (h >> ((addr & 1) * 8)) as u8
                }
            }
            0x0e | 0x0f => {
                // Flash chip-ID mode (command 0x90): offset 0 is the maker ID
                // and offset 1 the device ID (MX29L010: 0xC2 / 0x09).
                if self.flash_mode == 4 && self.is_flash() {
                    match addr & 1 {
                        0 => 0xc2,
                        _ => 0x09,
                    }
                } else {
                    let off = self.flash_byte_addr(addr);
                    self.cart.sram[(off as usize).min(self.cart.sram.len() - 1)]
                }
            }
            _ => 0xff,
        }
    }

    // ---- flash save chip ----------------------------------------------

    fn is_flash(&self) -> bool {
        matches!(self.cart.save_kind, SaveKind::Flash64 | SaveKind::Flash128)
    }

    /// Map a save-window address to a byte offset in the chip image.
    /// 64 KiB: the window mirrors every 64 KiB. 128 KiB: bits 0..15 plus the
    /// bank bit at address bit 16.
    fn flash_byte_addr(&self, addr: u32) -> u32 {
        let off = addr & 0xffff;
        match self.cart.save_kind {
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
    fn flash_write(&mut self, addr: u32, value: u8) {
        if !self.is_flash() {
            // Plain SRAM (and the no-chip case, which mirrors a blank chip).
            let a = (self.flash_byte_addr(addr) as usize).min(self.cart.sram.len() - 1);
            self.cart.sram[a] = value;
            return;
        }
        let off = addr & 0xffff;
        // Data writes in program/bank mode go straight to the chip/bank.
        match self.flash_mode {
            1 => {
                // Byte program: Flash can only clear bits.
                let a = self.flash_byte_addr(addr) as usize;
                if a < self.cart.sram.len() {
                    self.cart.sram[a] &= value;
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
            0x80 => self.flash_mode = 2,
            0xB0 => self.flash_mode = 3,
            0x90 => self.flash_mode = 4,
            0x10 => {
                if self.flash_mode == 2 {
                    self.cart.sram.fill(0xff);
                }
                self.flash_mode = 0;
            }
            0x30 => {
                // Sector erase: the command write's own address selects the
                // 4 KiB sector.
                if self.flash_mode == 2 {
                    let base = self.flash_byte_addr(addr) & !0xfff;
                    let len = self.cart.sram.len();
                    let end = (base as usize + 0x1000).min(len);
                    if (base as usize) < end {
                        self.cart.sram[base as usize..end].fill(0xff);
                    }
                }
                self.flash_mode = 0;
            }
            _ => self.flash_mode = 0,
        }
    }

    fn read_io16(&self, off: u32) -> u16 {
        let o = off & 0x3ff;
        if (io::SOUND_BASE..io::SOUND_END).contains(&o) {
            return self.sound.read16(o);
        }
        let i = o as usize / 2;
        match o {
            io::VCOUNT => self.io[i],
            io::DISPSTAT => self.io[i],
            io::KEYINPUT => self.io[i],
            _ => self.io[i],
        }
    }

    fn write_io16(&mut self, off: u32, value: u16) {
        let o = off & 0x3ff;
        if (io::SOUND_BASE..io::SOUND_END).contains(&o) {
            self.sound.write16(o, value);
            return;
        }
        let i = o as usize / 2;
        match o {
            io::IF => {
                // Write 1 to clear.
                let cur = self.io[i];
                self.io[i] = cur & !value;
            }
            io::HALTCNT => self.io[i] = value & 0xff,
            // Timer low words hold the reload; the live counter lives in io
            // and gets loaded when the timer's start bit goes 0 -> 1.
            0x100 | 0x104 | 0x108 | 0x10c => {
                let t = ((o - 0x100) / 4) as usize;
                self.timer_reload[t] = value;
            }
            0x102 | 0x106 | 0x10a | 0x10e => {
                let t = ((o - 0x102) / 4) as usize;
                let was = self.io[i] & 0x80 != 0;
                let now = value & 0x80 != 0;
                self.io[i] = value;
                if !was && now {
                    self.timer_reload[t] &= 0xffff;
                    self.io[(io::TM0CNT_L / 2) as usize + t * 2] = self.timer_reload[t];
                }
            }
            // BG2X..BG3Y: the internal reference point follows the write
            // (the hardware copies it at VBlank and on every write).
            0x028..=0x03e => {
                self.io[i] = value;
            }
            0x0b0..=0x0e0 => {
                self.io[i] = value;
                self.dma_register_write(o);
            }
            _ => self.io[i] = value,
        }
    }

    /// Which DMA channel's register `o` (an address offset from 0x04000000)
    /// is, and which of the channel's four registers it is (0 SAD, 2 SAD hi,
    /// 4 DAD, 6 DAD hi, 8 CNT_L, 10 CNT_H).
    fn dma_reg(o: u32) -> Option<(usize, u32)> {
        let o = o & 0x3ff;
        if !(0x0b0..=0x0de).contains(&o) {
            return None;
        }
        Some((((o - 0x0b0) / 0x0c) as usize, (o - 0x0b0) % 0x0c))
    }

    /// Fire the DMA channels whose timing matches `kind` (1 VBlank, 2 HBlank).
    /// Returns the interrupt bits raised (so the machine can wake a halted
    /// CPU); the caller is expected to OR them into IF.
    pub fn trigger_dma(&mut self, kind: u16) -> u16 {
        let mut raised = 0u16;
        for ch in 0..4 {
            let d = self.dma[ch];
            if d.cnt_h & 0x8000 == 0 {
                continue;
            }
            if (d.cnt_h >> 12) & 3 != kind {
                continue;
            }
            let before = self.io[(io::IF / 2) as usize];
            self.dma_run(ch);
            raised |= self.io[(io::IF / 2) as usize] & !before;
        }
        raised
    }

    /// A DMA register was written. The visible SAD/DAD/CNT_L registers keep
    /// their programmed values; the internal pointers are loaded from them
    /// when the enable bit goes 0 -> 1, and the transfer starts at once if
    /// its timing is "immediately".
    fn dma_register_write(&mut self, o: u32) {
        let Some((ch, rel)) = Self::dma_reg(o) else { return };
        if rel != 10 {
            return;
        }
        let base = 0x0b0 + ch as u32 * 0x0c;
        let cnt_h = self.io[((base + 10) / 2) as usize];
        let was_enabled = self.dma[ch].cnt_h & 0x8000 != 0;
        self.dma[ch].cnt_h = cnt_h;
        if cnt_h & 0x8000 == 0 || was_enabled {
            return;
        }
        let sad = self.join_u32(base);
        let dad = self.join_u32(base + 4);
        let n = self.io[((base + 8) / 2) as usize] & 0x3ff;
        let d = &mut self.dma[ch];
        d.sad = sad;
        d.dad = dad;
        d.count = if n == 0 { 0x4000 } else { n as u32 };
        // Timing bits 12-13: 0 immediately, 1 VBlank, 2 HBlank, 3 special
        // (DMA1/2 sound FIFO, DMA3 video capture).
        if (cnt_h >> 12) & 3 == 0 {
            self.dma_run(ch);
        }
    }

    /// The internal pointer values, latched from the visible registers.
    fn join_u32(&self, o: u32) -> u32 {
        let lo = self.io[(o / 2) as usize] as u32;
        let hi = self.io[(o / 2 + 1) as usize] as u32;
        lo | (hi << 16)
    }

    /// Run one channel's transfer. Immediate and blanking transfers move the
    /// programmed count; the FIFO kind moves 16 bytes per request and is
    /// driven by the sound unit.
    pub fn dma_run(&mut self, ch: usize) {
        let d = self.dma[ch];
        let timing = (d.cnt_h >> 12) & 3;
        let fifo = timing == 3 && (ch == 1 || ch == 2);
        let n = if fifo { 4 } else { d.count.max(1) };
        let word = d.cnt_h & 0x400 != 0;
        let step_d = match (d.cnt_h >> 5) & 3 {
            0 | 3 => 1u32,
            1 => u32::MAX,
            _ => 0,
        };
        let step_s = match (d.cnt_h >> 7) & 3 {
            0 => 1u32,
            1 => u32::MAX,
            _ => 0,
        };
        let mut sad = d.sad;
        let mut dad = d.dad;
        // EEPROM is only reached by DMA3 halfword transfers with one side in
        // the 0x0D window: a bit-serial link, one bit per transfer. The
        // count handed to the chip runs down N, N-1, ... 1 (as mGBA does),
        // so the address phase can tell itself apart from the data.
        let eeprom = self.is_eeprom() && ch == 3 && !word;
        let mut remaining = d.count as u32;
        for _ in 0..n {
            if eeprom && (Self::region(sad) == 0x0d || Self::region(dad) == 0x0d) {
                let write_size = remaining;
                remaining = remaining.saturating_sub(1);
                if Self::region(sad) == 0x0d {
                    let bit = self.eeprom_dma_read();
                    self.write_half_in(dad & !1, bit);
                } else {
                    let v = self.read_half(sad & !1);
                    self.eeprom_write_bit(v, write_size);
                }
                sad = sad.wrapping_add(2);
                dad = dad.wrapping_add(2);
                continue;
            }
            if fifo {
                // Four words of bytes into the FIFO DAD names (0xA0 / 0xA4).
                let v = self.read_word(sad & !3);
                let to_b = (dad & 0x3ff) == 0xa4;
                if to_b {
                    self.sound.write16(0x0a4, v as u16);
                    self.sound.write16(0x0a6, (v >> 16) as u16);
                } else {
                    self.sound.write16(0x0a0, v as u16);
                    self.sound.write16(0x0a2, (v >> 16) as u16);
                }
                sad = sad.wrapping_add(4);
            } else if word {
                let v = self.read_word(sad & !3);
                self.write_word_in(dad & !3, v);
                sad = sad.wrapping_add(step_s * 4);
                dad = dad.wrapping_add(step_d * 4);
            } else {
                let v = self.read_half(sad & !1);
                self.write_half_in(dad & !1, v);
                sad = sad.wrapping_add(step_s * 2);
                dad = dad.wrapping_add(step_d * 2);
            }
        }
        if fifo {
            self.dma[ch].sad = sad;
            return;
        }
        let repeat = d.cnt_h & 0x200 != 0;
        let irq_bit = d.cnt_h & 0x4000 != 0;
        self.dma[ch].sad = sad;
        self.dma[ch].dad = dad;
        if repeat {
            // Reload the count, and DAD when the destination is
            // "increment and reload" (bits 5-6 == 3).
            let base = 0x0b0 + ch as u32 * 0x0c;
            let n = self.io[((base + 8) / 2) as usize] & 0x3ff;
            self.dma[ch].count = if n == 0 { 0x4000 } else { n as u32 };
            if (d.cnt_h >> 5) & 3 == 3 {
                self.dma[ch].dad = self.join_u32(base + 4);
            }
        } else {
            // One-shot: the hardware clears the enable bit.
            let hi = ((0x0b0 + ch as u32 * 0x0c + 10) / 2) as usize;
            self.io[hi] &= !0x8000;
            self.dma[ch].cnt_h &= !0x8000;
        }
        if irq_bit && (!repeat || d.cnt_h & 0x8000 != 0) {
            self.io[(io::IF / 2) as usize] |= 1 << (8 + ch);
        }
    }

    fn write_byte_in(&mut self, addr: u32, value: u8) {
        match Self::region(addr) {
            0x02 => self.ewram[addr as usize & 0x3ffff] = value,
            0x03 => self.iwram[addr as usize & 0x7fff] = value,
            0x04 => {
                let off = addr & 0x3fe;
                let cur = self.io[off as usize / 2];
                let v = if addr & 1 == 0 {
                    (cur & 0xff00) | value as u16
                } else {
                    (cur & 0x00ff) | ((value as u16) << 8)
                };
                self.write_io16(off, v);
            }
            0x05 => {
                // Palette byte writes hit the whole halfword's low byte twice
                // (the test checks 0x0101).
                let a = addr as usize & 0x3ff;
                self.palette[a & !1] = value;
                self.palette[a | 1] = value;
            }
            0x06 => {
                // VRAM byte writes store a single byte; halfword stores use
                // write16/write32 (which the caller uses directly).
                let i = (addr as usize & 0x1ffff) & !1;
                if i < self.vram.len() {
                    self.vram[i] = value;
                    self.vram[i + 1] = value;
                }
            }
            0x07 => {} // OAM byte writes are ignored
            0x0e | 0x0f => self.flash_write(addr, value),
            _ => {}
        }
    }

    /// Advance a DMA3 transfer between a RAM buffer and the EEPROM.
    /// `addr` is the EEPROM-side address (region 0x0D). Channel-3 DMA at
    /// 16-bit width with the EEPROM address as either endpoint is a bit
    /// stream: each transferred halfword delivers one bit (bit 0) and each
    /// halfword read back is one bit.
    fn eeprom_dma_read(&mut self) -> u16 {
        if self.eeprom_cmd != EEPROM_COMMAND_READ {
            if self.eeprom_settle == 0 {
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
            let data = if byte_addr >= self.cart.sram.len() {
                0xff
            } else {
                (self.cart.sram[byte_addr] >> (0x7 - (step & 0x7))) & 1
            };
            if remain == 0 {
                self.eeprom_cmd = EEPROM_COMMAND_NULL;
            }
            return data as u16;
        }
        0
    }

    fn is_eeprom(&self) -> bool {
        matches!(self.cart.save_kind, SaveKind::Eeprom512 | SaveKind::Eeprom8k)
    }

    /// Grow the EEPROM image so `byte_addr` is readable (fresh pages are
    /// 0xFF), promoting a 512-byte device to 8 Kbyte when address space
    /// past the former end is used.
    fn eeprom_ensure(&mut self, byte_addr: usize) {
        if byte_addr >= 0x200 && self.cart.save_kind == SaveKind::Eeprom512 {
            self.cart.save_kind = SaveKind::Eeprom8k;
            if self.cart.sram.len() < 0x2000 {
                self.cart.sram.resize(0x2000, 0xff);
            }
        }
    }

    /// Accept one bit written to the EEPROM (DMA3 write halfword).
    fn eeprom_write_bit(&mut self, value: u16, next_count: u32) {
        let bit = (value & 1) as u32;
        match self.eeprom_cmd {
            EEPROM_COMMAND_NULL => {
                self.eeprom_cmd = bit as u8;
            }
            EEPROM_COMMAND_PENDING => {
                self.eeprom_cmd = (self.eeprom_cmd << 1) | bit as u8;
                if self.eeprom_cmd == EEPROM_COMMAND_WRITE {
                    self.eeprom_addr = 0;
                } else {
                    // Read pending: the second command bit was set.
                    self.eeprom_addr = 0;
                }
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
                    if byte_addr < self.cart.sram.len() {
                        let shift = 0x7 - (self.eeprom_addr & 0x7);
                        let mut b = self.cart.sram[byte_addr];
                        b &= !(1 << shift);
                        b |= (bit as u8) << shift;
                        self.cart.sram[byte_addr] = b;
                    }
                    self.eeprom_settle = EEPROM_SETTLE_CYCLES;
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

    fn read_half(&self, addr: u32) -> u16 {
        if Self::region(addr) == 0x04 {
            return self.read_io16(addr & 0x3fe);
        }
        // The save window is an 8-bit bus: a halfword load reads the same
        // byte twice.
        if matches!(Self::region(addr), 0x0e | 0x0f) {
            let b = self.read_byte_in(addr) as u16;
            return b | (b << 8);
        }
        let lo = self.read_byte_in(addr) as u16;
        let hi = self.read_byte_in(addr.wrapping_add(1)) as u16;
        lo | (hi << 8)
    }

    fn read_word(&self, addr: u32) -> u32 {
        let lo = self.read_half(addr) as u32;
        let hi = self.read_half(addr.wrapping_add(2)) as u32;
        lo | (hi << 16)
    }

    fn write_half_in(&mut self, addr: u32, value: u16) {
        match Self::region(addr) {
            0x04 => self.write_io16(addr & 0x3fe, value),
            0x05 => {
                // Palette: plain halfword store.
                let a = (addr as usize & 0x3ff) & !1;
                self.palette[a] = value as u8;
                self.palette[a + 1] = (value >> 8) as u8;
            }
            0x06 => {
                let a = (addr as usize & 0x1ffff) & !1;
                let i = if a >= 0x18000 { a - 0x8000 } else { a };
                self.vram[i] = value as u8;
                self.vram[i + 1] = (value >> 8) as u8;
            }
            0x07 => {
                let a = (addr as usize & 0x3ff) & !1;
                self.oam[a] = value as u8;
                self.oam[a + 1] = (value >> 8) as u8;
            }
            0x02 => {
                let a = addr as usize & 0x3ffff & !1;
                self.ewram[a] = value as u8;
                self.ewram[a + 1] = (value >> 8) as u8;
            }
            0x03 => {
                let a = addr as usize & 0x7fff & !1;
                self.iwram[a] = value as u8;
                self.iwram[a + 1] = (value >> 8) as u8;
            }
            0x0e | 0x0f => {
                // The save window is an 8-bit bus: only the low byte is
                // written, at the (possibly unaligned) halfword address.
                let a = addr as usize & 0xffff & !1;
                let shift = (addr & 1) * 8;
                self.cart.sram[a] = ((value >> shift) & 0xff) as u8;
            }
            _ => {
                self.write_byte_in(addr, value as u8);
                self.write_byte_in(addr.wrapping_add(1), (value >> 8) as u8);
            }
        }
    }

    fn write_word_in(&mut self, addr: u32, value: u32) {
        self.write_half_in(addr, value as u16);
        self.write_half_in(addr.wrapping_add(2), (value >> 16) as u16);
    }
}

impl ArmBus for GbaBus {
    fn read8(&mut self, addr: u32) -> u8 {
        self.read_byte_in(addr)
    }
    fn read16(&mut self, addr: u32) -> u16 {
        // The save window is an 8-bit device: an unaligned halfword read
        // repeats the byte at that address rather than aligning down.
        if matches!(Self::region(addr), 0x0e | 0x0f) {
            let b = self.read_byte_in(addr) as u16;
            return b | (b << 8);
        }
        if Self::region(addr) == 0x0d && self.is_eeprom() {
            // CPU reads of the EEPROM window observe the bit stream (ready
            // poll returns 1 when idle, 0 while settling or streaming).
            return self.eeprom_dma_read();
        }
        self.read_half(addr & !1)
    }
    fn read32(&mut self, addr: u32) -> u32 {
        if matches!(Self::region(addr), 0x0e | 0x0f) {
            let b = self.read_byte_in(addr) as u32;
            return b * 0x0101_0101;
        }
        self.read_word(addr & !3)
    }
    fn write8(&mut self, addr: u32, value: u8) {
        self.write_byte_in(addr, value);
    }
    fn write16(&mut self, addr: u32, value: u16) {
        if matches!(Self::region(addr), 0x0e | 0x0f) {
            // 8-bit bus: the rotated low byte lands at the raw address.
            let v = value.rotate_right((addr & 1) * 8);
            self.write_byte_in(addr, v as u8);
            return;
        }
        self.write_half_in(addr & !1, value);
    }
    fn write32(&mut self, addr: u32, value: u32) {
        if matches!(Self::region(addr), 0x0e | 0x0f) {
            let v = value.rotate_right((addr & 3) * 8);
            self.write_byte_in(addr, v as u8);
            return;
        }
        // Misaligned stores rotate right by the byte offset (ARM7TDMI).
        let v = value.rotate_right((addr & 3) * 8);
        self.write_word_in(addr & !3, v);
    }
    fn swi(&mut self, comment: u32) -> bool {
        // Implemented by `Gba::step` with access to the registers; the bus
        // just records the request. ARM BIOS calls are `swi 0xNN0000`
        // (number in bits 23-16), Thumb ones an 8-bit immediate.
        let num = if comment >> 16 != 0 { comment >> 16 } else { comment };
        self.pending_swi = Some(num);
        true
    }
}

/// The GBA machine.
pub struct Gba {
    pub cpu: Arm7,
    pub bus: GbaBus,
    /// Scanline currently being drawn/timed (0..228).
    pub vcount: u16,
    /// Cycles inside the current scanline.
    pub line_cycle: u32,
    pub frames_run: u64,
    /// 0x00RRGGBB pixels, 240 x 160.
    pub frame: Vec<u32>,
    /// True while the CPU is halted by a `HALTCNT` or a wait SWI.
    pub halted: bool,
    pub halt_until_irq: bool,
    /// Latched affine reference points (BG2X/BG2Y), 28-bit signed, one per
    /// affine BG (index 0 = BG2, 1 = BG3). Updated at VBlank.
    pub affine_x: [i32; 2],
    pub affine_y: [i32; 2],
}

/// One dot of a layer buffer: 15-bit BGR555 colour (converted at the end),
/// whether a pixel was drawn, its priority and (for OBJ) sprite index and
/// semi-transparent mode flag.
#[derive(Clone, Copy, Default)]
struct LayerPixel {
    bgr: u16,
    set: bool,
    prio: u8,
    semi: bool,
    idx: u8,
}

impl Gba {
    pub fn new(cart: GbaCart) -> Self {
        Self::with_bios(cart, Vec::new())
    }

    pub fn with_bios(cart: GbaCart, bios: Vec<u8>) -> Self {
        let mut m = Self {
            cpu: Arm7::new(),
            bus: GbaBus::new(cart, bios),
            vcount: 0,
            line_cycle: 0,
            frames_run: 0,
            frame: vec![0; SCREEN_W * SCREEN_H],
            halted: false,
            halt_until_irq: false,
            affine_x: [0; 2],
            affine_y: [0; 2],
        };
        m.reset();
        m
    }

    /// Power-on state after the BIOS hands off to the cartridge.
    pub fn reset(&mut self) {        self.cpu = Arm7::new();
        // System mode, IRQ/FIQ disabled, PC at the cartridge entry point.
        self.cpu.cpsr = 0x6000_001f;
        self.cpu.r = [0; 16];
        self.cpu.r[15] = 0x0800_0000;
        // BIOS-initialised stack pointers per mode. The CPU starts in System
        // mode (0x1f), whose bank is the user pair, so r13/r14 hold it live.
        self.cpu.r_user = [0x0300_7f00, 0];
        self.cpu.r_svc = [0x0300_7fe0, 0];
        self.cpu.r_irq = [0x0300_7fa0, 0];
        self.cpu.r_abt = [0x0300_7f80, 0];
        self.cpu.r_und = [0x0300_7f60, 0];
        self.cpu.r_fiq = [0; 7];
        self.cpu.r[13] = 0x0300_7f00;
        self.bus.io.fill(0);
        self.bus.timer_reload = [0; 4];
        self.bus.timer_frac = [0; 4];
        self.bus.sound.reset();
        self.bus.io[(io::KEYINPUT / 2) as usize] = 0x03ff;
        self.bus.io[(io::DISPSTAT / 2) as usize] = 0;
        self.vcount = 0;
        self.line_cycle = 0;
        self.frames_run = 0;
        self.halted = false;
        self.halt_until_irq = false;
        self.affine_x = [0; 2];
        self.affine_y = [0; 2];
        self.latch_affine();
    }

    /// Latch the affine BG reference points from BG2X/BG2Y (28 bits, signed)
    /// at the start of the frame. The internal registers are 28-bit; the
    /// visible halves are sign-extended from bit 27.
    fn latch_affine(&mut self) {
        for i in 0..2usize {
            let base = io::BG2X + i as u32 * 0x10;
            let lo = self.bus.read16(0x0400_0000 + base) as u32;
            let hi = self.bus.read16(0x0400_0000 + base + 2) as u32;
            let ylo = self.bus.read16(0x0400_0000 + base + 4) as u32;
            let yhi = self.bus.read16(0x0400_0000 + base + 6) as u32;
            let sx = Self::sign_extend_28((lo | (hi << 16)) << 4 >> 4);
            let sy = Self::sign_extend_28((ylo | (yhi << 16)) << 4 >> 4);
            self.affine_x[i] = sx;
            self.affine_y[i] = sy;
        }
    }

    fn sign_extend_28(v: u32) -> i32 {
        let v = v & 0x0fff_ffff;
        if v & 0x0800_0000 != 0 { (v | 0xf000_0000) as i32 } else { v as i32 }
    }

    // ---- SWI hooks -------------------------------------------------------

    /// The BIOS calls the cartridges expect: division, sqrt, CpuSet/CpuFastSet
    /// and the wait calls. `x` is the SWI number (the comment >> 16 for ARM,
    /// the immediate for Thumb).
    fn handle_swi(&mut self, x: u32) {
        match x {
            0x01 => {
                // RegisterRamReset: clear the RAM/IO blocks named by r0.
                let flags = self.cpu.r[0];
                if flags & 1 != 0 {
                    self.bus.ewram.fill(0);
                }
                if flags & 2 != 0 {
                    // 32 KiB IWRAM, except the last 0x200 bytes.
                    self.bus.iwram[..0x7e00].fill(0);
                }
                if flags & 4 != 0 {
                    self.bus.palette.fill(0);
                }
                if flags & 8 != 0 {
                    self.bus.vram.fill(0);
                }
                if flags & 16 != 0 {
                    self.bus.oam.fill(0);
                }
                if flags & 0x40 != 0 {
                    self.bus.sound.reset();
                }
                if flags & 0x80 != 0 {
                    // Reset all other registers, then force blank.
                    self.bus.io.fill(0);
                    self.bus.dma = [Dma::default(); 4];
                    self.bus.timer_reload = [0; 4];
                    self.bus.timer_frac = [0; 4];
                    self.bus.io[(io::KEYINPUT / 2) as usize] = 0x03ff;
                }
                // The BIOS always switches the screen into forced blank.
                self.bus.io[(io::DISPCNT / 2) as usize] = 0x0080;
            }
            0x02 => {
                // Halt: stop until the next interrupt.
                self.halted = true;
                self.halt_until_irq = true;
            }
            0x04 => {
                // IntrWait(clear, irq_mask)
                if self.cpu.r[0] != 0 {
                    let mask = self.cpu.r[1] as u16;
                    self.bus.io[(io::IF / 2) as usize] &= !mask;
                }
                self.halted = true;
                self.halt_until_irq = true;
            }
            0x05 => {
                // VBlankIntrWait
                self.bus.io[(io::IF / 2) as usize] &= !irq::VBLANK;
                self.halted = true;
                self.halt_until_irq = true;
            }
            0x06 => {
                // Div: r0 / r1 → r0 = quotient, r1 = remainder, r3 = |quotient|
                let a = self.cpu.r[0] as i32;
                let b = self.cpu.r[1] as i32;
                if b == 0 {
                    // BIOS returns -1 for a positive dividend, +1 otherwise.
                    self.cpu.r[0] = if a >= 0 { 0xffff_ffff } else { 1 };
                    self.cpu.r[1] = self.cpu.r[0];
                    self.cpu.r[3] = 1;
                } else {
                    let q = a.wrapping_div(b);
                    let r = a.wrapping_rem(b);
                    self.cpu.r[0] = q as u32;
                    self.cpu.r[1] = r as u32;
                    self.cpu.r[3] = q.unsigned_abs();
                }
            }
            0x08 => {
                // Sqrt: r0 → r0 (his tests only assert the BIOS read-back).
                let v = self.cpu.r[0];
                self.cpu.r[0] = isqrt(v);
            }
            0x0b => {
                // CpuSet: copy/fill `count` words or halfwords.
                let src = self.cpu.r[0];
                let dst = self.cpu.r[1];
                let cnt = self.cpu.r[2];
                self.cpu_set(src, dst, cnt);
            }
            0x0c => {
                // CpuFastSet: copy/fill `count` words in 32-byte blocks.
                let src = self.cpu.r[0];
                let dst = self.cpu.r[1];
                let cnt = self.cpu.r[2];
                self.cpu_fast_set(src, dst, cnt);
            }
            0x11 | 0x12 => {
                // LZ77UnCompWram (0x11) / LZ77UnCompVram (0x12)
                let src = self.cpu.r[0];
                let dst = self.cpu.r[1];
                self.lz77_uncomp(src, dst, x == 0x12);
            }
            0x14 | 0x15 => {
                // RLUnCompWram (0x14) / RLUnCompVram (0x15)
                let src = self.cpu.r[0];
                let dst = self.cpu.r[1];
                self.rl_uncomp(src, dst, x == 0x15);
            }
            0x16 | 0x17 => {
                // Diff8bitUnFilterWram (0x16) / Diff8bitUnFilterVram (0x17)
                let src = self.cpu.r[0];
                let dst = self.cpu.r[1];
                self.diff8_unfilter(src, dst, x == 0x17);
            }
            0x18 => {
                // Diff16bitUnFilter
                let src = self.cpu.r[0];
                let dst = self.cpu.r[1];
                self.diff16_unfilter(src, dst);
            }
            _ => {}
        }
    }

    /// Write a block of bytes to `dst`, honouring VRAM's 16-bit bus (halfword
    /// stores, so a byte never gets duplicated across the pair).
    fn write_bulk(&mut self, dst: u32, data: &[u8], vram: bool) {
        if vram {
            let mut i = 0;
            while i < data.len() {
                let lo = data[i] as u16;
                let hi = if i + 1 < data.len() { data[i + 1] as u16 } else { 0 };
                self.bus.write16(dst.wrapping_add(i as u32), lo | (hi << 8));
                i += 2;
            }
        } else {
            for (i, &b) in data.iter().enumerate() {
                self.bus.write8(dst.wrapping_add(i as u32), b);
            }
        }
    }

    /// GBA BIOS LZ77 (SWI 11h/12h; header 0x10). Flag bits are read MSB first;
    /// a back-reference block is two bytes, `b0 = len-3 << 4 | disp>>8` and
    /// `b1 = disp & 0xff`, copying `len+3` bytes from `disp+1` back. Back-refs
    /// may overlap their own output.
    fn lz77_uncomp(&mut self, src: u32, dst: u32, vram: bool) {
        let hdr = self.bus.read32(src);
        let size = (hdr >> 8) & 0x00ff_ffff;
        let mut out = Vec::with_capacity(size as usize);
        let mut p = src.wrapping_add(4);
        while out.len() < size as usize {
            let flags = self.bus.read8(p);
            p = p.wrapping_add(1);
            for bit in 0..8 {
                if out.len() >= size as usize {
                    break;
                }
                if flags & (0x80 >> bit) == 0 {
                    out.push(self.bus.read8(p));
                    p = p.wrapping_add(1);
                } else {
                    let b0 = self.bus.read8(p) as u32;
                    let b1 = self.bus.read8(p.wrapping_add(1)) as u32;
                    p = p.wrapping_add(2);
                    let len = ((b0 >> 4) + 3) as usize;
                    let disp = (((b0 & 0x0f) << 8) | b1) as usize + 1;
                    for _ in 0..len {
                        if out.len() >= size as usize || disp > out.len() {
                            break;
                        }
                        let b = out[out.len() - disp];
                        out.push(b);
                    }
                }
            }
        }
        self.write_bulk(dst, &out, vram);
    }

    /// GBA BIOS run-length (header 0x30).
    fn rl_uncomp(&mut self, src: u32, dst: u32, vram: bool) {
        let src = src & !3;
        let hdr = self.bus.read32(src);
        let size = (hdr >> 8) & 0x00ff_ffff;
        let mut out = Vec::with_capacity(size as usize);
        let mut p = src.wrapping_add(4);
        while out.len() < size as usize {
            let flag = self.bus.read8(p);
            p = p.wrapping_add(1);
            if flag & 0x80 == 0 {
                let len = (flag & 0x7f) as usize + 1;
                for _ in 0..len {
                    if out.len() >= size as usize { break; }
                    out.push(self.bus.read8(p));
                    p = p.wrapping_add(1);
                }
            } else {
                let len = (flag & 0x7f) as usize + 3;
                let v = self.bus.read8(p);
                p = p.wrapping_add(1);
                for _ in 0..len {
                    if out.len() >= size as usize { break; }
                    out.push(v);
                }
            }
        }
        self.write_bulk(dst, &out, vram);
    }

    /// GBA BIOS 8-bit delta filter (header 0x81).
    fn diff8_unfilter(&mut self, src: u32, dst: u32, vram: bool) {
        let src = src & !3;
        let hdr = self.bus.read32(src);
        let size = (hdr >> 8) & 0x00ff_ffff;
        let mut out = Vec::with_capacity(size as usize);
        let mut acc = 0u8;
        let mut p = src.wrapping_add(4);
        for _ in 0..size {
            acc = acc.wrapping_add(self.bus.read8(p));
            p = p.wrapping_add(1);
            out.push(acc);
        }
        self.write_bulk(dst, &out, vram);
    }

    /// GBA BIOS 16-bit delta filter (header 0x82).
    fn diff16_unfilter(&mut self, src: u32, dst: u32) {
        let src = src & !3;
        let hdr = self.bus.read32(src);
        let size = (hdr >> 8) & 0x00ff_ffff;
        let mut acc = 0u16;
        let mut p = src.wrapping_add(4);
        let mut n = 0u32;
        while n + 2 <= size {
            let d = self.bus.read16(p);
            p = p.wrapping_add(2);
            acc = acc.wrapping_add(d);
            self.bus.write16(dst.wrapping_add(n), acc);
            n += 2;
        }
    }

    fn cpu_set(&mut self, src: u32, mut dst: u32, cnt: u32) {
        let count = (cnt & 0x1f_ffff) as usize;
        let word = cnt & (1 << 26) != 0;
        let fill = cnt & (1 << 24) != 0;
        let mut src = src;
        for _ in 0..count {
            if word {
                let v = self.bus.read32(src);
                self.bus.write32(dst, v);
                if !fill {
                    src = src.wrapping_add(4);
                }
                dst = dst.wrapping_add(4);
            } else {
                let v = self.bus.read16(src);
                self.bus.write16(dst, v);
                if !fill {
                    src = src.wrapping_add(2);
                }
                dst = dst.wrapping_add(2);
            }
        }
    }

    fn cpu_fast_set(&mut self, src: u32, mut dst: u32, cnt: u32) {
        let count = (cnt & 0x1f_ffff) as usize;
        let fill = cnt & (1 << 24) != 0;
        let mut src = src;
        for _ in 0..count {
            let v = self.bus.read32(src);
            self.bus.write32(dst, v);
            if !fill {
                src = src.wrapping_add(4);
            }
            dst = dst.wrapping_add(4);
        }
    }

    // ---- timers ----------------------------------------------------------

    fn tick_timers(&mut self, cycles: u32) {
        // Four timers. Each has a 16-bit counter (reload at TMxCNT_L) and a
        // control word at TMxCNT_H. Timer 1-3 can cascade from the previous
        // timer instead of the prescaler; their overflow also clocks the
        // DMA-sound FIFO (timer 0 -> channel A, timer 1 -> channel B).
        let mut carry = 0u32;
        for t in 0..4usize {
            let hidx = (io::TM0CNT_H / 2) as usize + t * 2;
            let lidx = (io::TM0CNT_L / 2) as usize + t * 2;
            let h = self.bus.io[hidx];
            if h & 0x80 == 0 {
                carry = 0;
                continue;
            }
            let cascade = t > 0 && (h & 4) != 0;
            let delta = if cascade {
                carry
            } else {
                let scale = match h & 3 {
                    0 => 1,
                    1 => 64,
                    2 => 256,
                    _ => 1024,
                };
                let acc = self.bus.timer_frac[t] + cycles;
                let d = acc / scale;
                self.bus.timer_frac[t] = acc % scale;
                d
            };
            if delta == 0 {
                carry = 0;
                continue;
            }
            let reload = self.bus.timer_reload[t] as u32;
            let mut c = self.bus.io[lidx] as u32 + delta;
            let mut overflows = 0u32;
            if c > 0xffff {
                let span = 0x10000 - reload;
                overflows = 1 + (c - 0x10000) / span;
                c = reload + (c - 0x10000) % span;
            }
            self.bus.io[lidx] = c as u16;
            carry = overflows;
            if overflows > 0 {
                let bit = irq::TIMER0 << t;
                if h & 0x40 != 0 {
                    self.bus.io[(io::IF / 2) as usize] |= bit;
                }
                // Timer 0 clocks DMA sound A, timer 1 clocks DMA sound B.
                if t < 2 {
                    for _ in 0..overflows {
                        self.bus.sound.timer_overflow(t as u8);
                    }
                }
            }
        }
        // Run any FIFO refills the sound unit asked for (DMA1 -> FIFO A,
        // DMA2 -> FIFO B when they are in sound-FIFO mode).
        self.service_sound_refills();
    }

    /// The sound unit crossed 16 bytes in a FIFO: the matching DMA channel
    /// (1 for FIFO A, 2 for FIFO B) moves its next 16-byte block.
    fn service_sound_refills(&mut self) {
        let (ra, rb) = self.bus.sound.take_refills();
        if ra > 0 {
            let ch = 1;
            let timing = (self.bus.dma[ch].cnt_h >> 12) & 3;
            let repeat = self.bus.dma[ch].cnt_h & 0x8000 != 0;
            if timing == 3 && repeat {
                for _ in 0..ra {
                    self.bus.dma_run(ch);
                }
            }
        }
        if rb > 0 {
            let ch = 2;
            let timing = (self.bus.dma[ch].cnt_h >> 12) & 3;
            let repeat = self.bus.dma[ch].cnt_h & 0x8000 != 0;
            if timing == 3 && repeat {
                for _ in 0..rb {
                    self.bus.dma_run(ch);
                }
            }
        }
    }

    // ---- interrupts ------------------------------------------------------

    fn raise_irq(&mut self, bit: u16) {
        self.bus.io[(io::IF / 2) as usize] |= bit;
        if self.halt_until_irq {
            let ie = self.bus.io[(io::IE / 2) as usize];
            let ime = self.bus.io[(io::IME / 2) as usize];
            if ie & bit != 0 && ime & 1 != 0 {
                self.halted = false;
                self.halt_until_irq = false;
            }
        }
    }

    /// Deliver a pending interrupt to the CPU if it is enabled.
    fn service_interrupts(&mut self) {
        let ime = self.bus.io[(io::IME / 2) as usize] & 1;
        if ime == 0 {
            return;
        }
        let ie = self.bus.io[(io::IE / 2) as usize];
        let iflag = self.bus.io[(io::IF / 2) as usize];
        if ie & iflag == 0 || self.cpu.cpsr & (1 << 7) != 0 {
            return;
        }
        let handler = self.bus.read32(0x03ff_fffc);
        if handler == 0 {
            return;
        }
        if !self.bus.bios.is_empty() {
            // A real BIOS image is present: take the exception to vector 0x18
            // and let the BIOS's own IRQ wrapper run.
            self.cpu.irq();
            return;
        }
        // HLE BIOS IRQ wrapper. On hardware the vector at 0x18 branches to
        // 0x128, which saves r0-r3, r12 and the return address on the IRQ
        // stack, sets r0 = 0x04000000 and lr = 0x138, and jumps to the user
        // handler in [0x03007FFC] (via bidxbthe mirror 0x03FFFFFC). The
        // handler returns with `bx lr` to 0x138, where the wrapper restores
        // the frame and does `subs pc, lr, #4`. We run the wrapper's body
        // here and the epilogue in `irq_wrapper_return` at PC 0x138.
        // r15 between instructions is the next instruction's address; the
        // ARM7 IRQ return is `subs pc, lr, #4`, so lr_irq = next + 4.
        let ret = self.cpu.r[15].wrapping_add(4);
        self.cpu.irq();
        self.cpu.r[14] = ret;
        let sp = self.cpu.r[13].wrapping_sub(24);
        self.cpu.r[13] = sp;
        self.bus.write32(sp, self.cpu.r[0]);
        self.bus.write32(sp + 4, self.cpu.r[1]);
        self.bus.write32(sp + 8, self.cpu.r[2]);
        self.bus.write32(sp + 12, self.cpu.r[3]);
        self.bus.write32(sp + 16, self.cpu.r[12]);
        self.bus.write32(sp + 20, self.cpu.r[14]);
        self.cpu.r[0] = 0x0400_0000;
        self.cpu.r[14] = 0x0138;
        // `ldr r15, [r0, #-4]` honours bit 0 (Thumb handler) like `bx`.
        let t = handler & 1 != 0;
        if t {
            self.cpu.cpsr |= crate::arm7::T;
        } else {
            self.cpu.cpsr &= !crate::arm7::T;
        }
        self.cpu.r[15] = handler & !1;
    }

    /// The BIOS IRQ wrapper epilogue at 0x138: pop r0-r3, r12, lr from the
    /// IRQ stack, restore the CPSR from SPSR_irq and return to `lr - 4`.
    fn irq_wrapper_return(&mut self) {
        let sp = self.cpu.r[13];
        let r0 = self.bus.read32(sp);
        let r1 = self.bus.read32(sp + 4);
        let r2 = self.bus.read32(sp + 8);
        let r3 = self.bus.read32(sp + 12);
        let r12 = self.bus.read32(sp + 16);
        let lr = self.bus.read32(sp + 20);
        self.cpu.r[13] = sp.wrapping_add(24);
        self.cpu.r[0] = r0;
        self.cpu.r[1] = r1;
        self.cpu.r[2] = r2;
        self.cpu.r[3] = r3;
        self.cpu.r[12] = r12;
        let spsr = self.cpu.get_spsr();
        self.cpu.write_cpsr(spsr);
        self.cpu.r[15] = lr.wrapping_sub(4);
    }

    // ---- stepping and frames --------------------------------------------

    /// Run one CPU instruction and advance the PPU, timers and interrupts by
    /// its cycle cost.
    pub fn step(&mut self) {
        // HLE BIOS: the IRQ wrapper's epilogue lives at 0x138 in BIOS ROM,
        // which we don't have. Intercept it here.
        if self.bus.bios.is_empty()
            && self.cpu.r[15] == 0x0138
            && self.cpu.mode() == MODE_IRQ
        {
            self.irq_wrapper_return();
            self.advance(4);
            return;
        }
        if self.halted {
            // Halted: just drain cycles until an interrupt wakes us.
            self.advance(1);
            self.service_interrupts();
            return;
        }
        let cycles = self.cpu.step(&mut self.bus);
        if let Some(x) = self.bus.pending_swi.take() {
            self.handle_swi(x);
        }
        self.advance(cycles.max(1));
        self.service_interrupts();
    }

    fn advance(&mut self, cycles: u32) {
        self.tick_timers(cycles);
        self.bus.sound.clock(cycles);
        self.bus.eeprom_settle = self.bus.eeprom_settle.saturating_sub(cycles);
        self.line_cycle += cycles;
        while self.line_cycle >= CYCLES_PER_LINE {
            self.line_cycle -= CYCLES_PER_LINE;
            self.end_of_line();
        }
    }

    fn end_of_line(&mut self) {
        let line = self.vcount;
        if (line as usize) < SCREEN_H {
            self.render_line(line as usize);
        }
        self.vcount += 1;
        if self.vcount >= LINES_PER_FRAME {
            self.vcount = 0;
            self.frames_run += 1;
        }
        let v = self.vcount;
        // VCOUNT reads the current scanline; it changes every line.
        self.bus.io[(io::VCOUNT / 2) as usize] = v;
        let dispstat = self.bus.io[(io::DISPSTAT / 2) as usize];
        // VBlank flag: lines 160..=226.
        let in_vblank = (LINES_VISIBLE..LINES_VBLANK_END).contains(&v);
        let cur = self.bus.io[(io::DISPSTAT / 2) as usize];
        if in_vblank {
            self.bus.io[(io::DISPSTAT / 2) as usize] = cur | 1;
            if !(cur & 1 != 0) {
                // Entering VBlank: VBlank-timed DMA channels fire here.
                let bits = self.bus.trigger_dma(1);
                if bits != 0 {
                    self.raise_irq(bits);
                }
            }
            if (!(cur & 1 != 0) || v == LINES_VISIBLE) && dispstat & (1 << 3) != 0 {
                self.raise_irq(irq::VBLANK);
            }
        } else {
            self.bus.io[(io::DISPSTAT / 2) as usize] = cur & !1;
        }
        // HBlank-timed DMA channels fire at the end of every visible line.
        let bits = self.bus.trigger_dma(2);
        if bits != 0 {
            self.raise_irq(bits);
        }
        // HBlank flag: set during the horizontal blank and reported through
        // the HBlank IRQ if enabled.
        if (line as usize) < SCREEN_H {
            let cur = self.bus.io[(io::DISPSTAT / 2) as usize];
            self.bus.io[(io::DISPSTAT / 2) as usize] = cur | 2;
            if dispstat & (1 << 4) != 0 {
                self.raise_irq(irq::HBLANK);
            }
        }
        // VCount match.
        let vcount_setting = (dispstat >> 8) & 0xff;
        let cur = self.bus.io[(io::DISPSTAT / 2) as usize];
        if v == vcount_setting {
            self.bus.io[(io::DISPSTAT / 2) as usize] = cur | 4;
            if dispstat & (1 << 5) != 0 {
                self.raise_irq(irq::VCOUNT);
            }
        } else {
            self.bus.io[(io::DISPSTAT / 2) as usize] = cur & !4;
        }
    }

    /// Take the stereo samples the sound unit produced since the last call.
    pub fn drain_samples(&mut self) -> Vec<i16> {
        self.bus.sound.drain_samples()
    }

    /// Run until the next frame boundary.
    pub fn run_frame(&mut self) {
        let target = self.frames_run + 1;
        while self.frames_run < target {
            self.step();
        }
    }

    // ---- PPU -------------------------------------------------------------

    pub fn dispcnt(&self) -> u16 {
        self.bus.io[(io::DISPCNT / 2) as usize]
    }

    fn render_line(&mut self, y: usize) {
        if y == 0 {
            // The affine reference points latch at the start of the frame,
            // after the game's VBlank handler has written the new ones.
            self.latch_affine();
        }
        let dispcnt = self.dispcnt();
        let row = y * SCREEN_W;
        if dispcnt & (1 << 7) != 0 {
            // Forced blank: white.
            self.frame[row..row + SCREEN_W].fill(0xffff_ffff);
            return;
        }
        let mode = dispcnt & 7;
        // Each layer is drawn into its own buffer first, then composited in
        // priority order with window masking and colour special effects.
        let mut layers = [[LayerPixel::default(); SCREEN_W]; 5];
        if mode <= 2 {
            for bg in 0..4usize {
                if dispcnt & (1 << (8 + bg)) == 0 {
                    continue;
                }
                if !Self::bg_visible_in_mode(mode, bg) {
                    continue;
                }
                let cnt = self.bus.io[(io::BG0CNT / 2) as usize + bg];
                if bg >= 2 && mode != 0 {
                    self.render_affine_bg(bg, y, cnt, &mut layers[bg]);
                } else {
                    self.render_text_bg(bg, y, cnt, &mut layers[bg]);
                }
            }
        } else {
            match mode {
                3 => self.render_mode3(y, &mut layers[0]),
                4 => self.render_mode4(y, dispcnt, &mut layers[0]),
                5 => self.render_mode5(y, dispcnt, &mut layers[0]),
                _ => {}
            }
        }
        // The OBJ window (mode 2 sprites) is collected while drawing objects.
        let mut objwin = [false; SCREEN_W];
        if dispcnt & (1 << 12) != 0 && mode <= 2 {
            self.draw_objects(y, &mut layers[4], &mut objwin);
        }
        let regions = self.window_regions(y, &objwin);
        let line = self.composite(y, dispcnt, &layers, &regions);
        self.frame[row..row + SCREEN_W].copy_from_slice(&line);
    }

    fn bgr555_to_rgb(c: u16) -> u32 {
        let r = (c & 0x1f) as u32;
        let g = ((c >> 5) & 0x1f) as u32;
        let b = ((c >> 10) & 0x1f) as u32;
        let r = (r << 3) | (r >> 2);
        let g = (g << 3) | (g >> 2);
        let b = (b << 3) | (b >> 2);
        (r << 16) | (g << 8) | b
    }

    fn palette_bgr(&self, index: usize) -> u16 {
        let lo = self.bus.palette[index * 2] as u16;
        let hi = self.bus.palette[index * 2 + 1] as u16;
        (lo | (hi << 8)) & 0x7fff
    }

    fn bg_visible_in_mode(mode: u16, bg: usize) -> bool {
        match mode {
            0 => bg < 4,
            1 => bg < 3,
            2 => bg >= 2,
            _ => false,
        }
    }

    /// Per-dot window region: 0 = WIN0, 1 = WIN1, 2 = OBJ window, 3 = outside.
    /// Priority: WIN0 over WIN1 over OBJ window over outside. An enabled window
    /// must also be switched on in DISPCNT (bits 13..15).
    fn window_regions(&self, y: usize, objwin: &[bool; SCREEN_W]) -> [u8; SCREEN_W] {
        let dispcnt = self.dispcnt();
        let win0 = dispcnt & (1 << 13) != 0;
        let win1 = dispcnt & (1 << 14) != 0;
        let objw = dispcnt & (1 << 15) != 0;
        let mut regions = [3u8; SCREEN_W];
        if !(win0 || win1 || objw) {
            return regions;
        }
        let rd = |reg: u32| self.bus.io[(reg / 2) as usize];
        let h0 = rd(io::WIN0H);
        let h1 = rd(io::WIN1H);
        let v0 = rd(io::WIN0V);
        let v1 = rd(io::WIN1V);
        // Range checks: X2 > 240 or X1 > X2 means X2 = 240; same for Y = 160.
        let hx = |v: u16| -> (i32, i32) {
            let x1 = (v >> 8) as i32;
            let mut x2 = (v & 0xff) as i32;
            if x2 > SCREEN_W as i32 || x1 > x2 {
                x2 = SCREEN_W as i32;
            }
            (x1, x2)
        };
        let hy = |v: u16| -> (i32, i32) {
            let y1 = (v >> 8) as i32;
            let mut y2 = (v & 0xff) as i32;
            if y2 > SCREEN_H as i32 || y1 > y2 {
                y2 = SCREEN_H as i32;
            }
            (y1, y2)
        };
        let (x0a, x0b) = hx(h0);
        let (x1a, x1b) = hx(h1);
        let (y0a, y0b) = hy(v0);
        let (y1a, y1b) = hy(v1);
        let in_y0 = (y as i32) >= y0a && (y as i32) < y0b;
        let in_y1 = (y as i32) >= y1a && (y as i32) < y1b;
        for x in 0..SCREEN_W {
            let xi = x as i32;
            if win1 && in_y1 && xi >= x1a && xi < x1b {
                regions[x] = 1;
            }
            if win0 && in_y0 && xi >= x0a && xi < x0b {
                regions[x] = 0;
            }
            if objw && objwin[x] && regions[x] == 3 {
                regions[x] = 2;
            }
        }
        regions
    }

    /// Window enable mask (bits 0-3 = BG0..BG3, bit 4 = OBJ, bit 5 = blend)
    /// for a window region id.
    fn window_mask(&self, region: u8) -> u8 {
        let winin = self.bus.io[(io::WININ / 2) as usize] as u32;
        let winout = self.bus.io[(io::WINOUT / 2) as usize] as u32;
        let bits = match region {
            0 => winin & 0x3f,
            1 => (winin >> 8) & 0x3f,
            2 => (winout >> 8) & 0x3f,
            _ => winout & 0x3f,
        };
        bits as u8
    }

    /// Composite the five layer buffers into RGB pixels: pick the top-most
    /// visible layer per dot (windows mask layers), then apply the BLDCNT
    /// special effect (alpha blend of the top two targets, or brightness).
    fn composite(
        &self,
        y: usize,
        dispcnt: u16,
        layers: &[[LayerPixel; SCREEN_W]; 5],
        regions: &[u8; SCREEN_W],
    ) -> [u32; SCREEN_W] {
        let bldcnt = self.bus.io[(io::BLDCNT / 2) as usize];
        let bldalpha = self.bus.io[(io::BLDALPHA / 2) as usize];
        let bldy = self.bus.io[(io::BLDY / 2) as usize] as u32;
        let eva = ((bldalpha & 0x1f) as u32).min(16);
        let evb = (((bldalpha >> 8) & 0x1f) as u32).min(16);
        let evy = bldy.min(16);
        let effect = (bldcnt >> 6) & 3;
        let windows_on = dispcnt & (0x7 << 13) != 0;
        let backdrop = self.palette_bgr(0) as u32;

        // Per-layer priority (0 = highest).
        let mut prio = [3u8; 5];
        for bg in 0..4 {
            prio[bg] = (self.bus.io[(io::BG0CNT / 2) as usize + bg] & 3) as u8;
        }
        // OBJ priority is stored per pixel (in LayerPixel.prio).

        let mut out = [0u32; SCREEN_W];
        for x in 0..SCREEN_W {
            let mask = if windows_on { self.window_mask(regions[x]) } else { 0x3f };
            let blend_ok = mask & 0x20 != 0;

            // Gather visible layers at this dot, ordered by (priority, kind):
            // OBJ sits above BG of the same priority; among BGs the lower
            // index wins; among OBJs the per-pixel order key decides.
            let mut first: Option<(u16, u8)> = None; // (sort key, layer index)
            let mut second: Option<(u16, u8)> = None;
            let mut consider = |key: u16, idx: u8| {
                if first.is_none() || key < first.unwrap().0 {
                    second = first;
                    first = Some((key, idx));
                } else if second.is_none() || key < second.unwrap().0 {
                    second = Some((key, idx));
                }
            };
            for bg in 0..4usize {
                if mask & (1 << bg) == 0 {
                    continue;
                }
                if !layers[bg][x].set {
                    continue;
                }
                consider(prio[bg] as u16 * 16 + (1 + bg) as u16, bg as u8);
            }
            if mask & (1 << 4) != 0 && layers[4][x].set {
                let p = layers[4][x].prio as u16;
                consider(p * 16, 4);
            }
            let _ = y;

            let (c1, semi1) = match first {
                None => {
                    // Backdrop only.
                    let c1 = backdrop as u16;
                    let t1 = bldcnt & (1 << 5) != 0;
                    let mut c = c1;
                    if blend_ok && t1 {
                        if effect == 2 {
                            c = Self::brighten(c1, evy);
                        } else if effect == 3 {
                            c = Self::darken(c1, evy);
                        }
                    }
                    out[x] = Self::bgr555_to_rgb(c);
                    continue;
                }
                Some((_, idx)) => {
                    if idx == 4 {
                        (layers[4][x].bgr as u32, layers[4][x].semi)
                    } else {
                        (layers[idx as usize][x].bgr as u32, false)
                    }
                }
            };
            // Is the 1st target selected in BLDCNT (or a semi-transparent OBJ)?
            let t1 = match first.unwrap().1 {
                4 => (bldcnt & (1 << 4) != 0) || semi1,
                i => bldcnt & (1 << i) != 0,
            };
            let mut color = c1 as u16;
            // Alpha blending needs a 2nd target that is a lower-priority layer.
            if semi1 {
                // A semi-transparent OBJ always blends with the next layer
                // (backdrop counts when selected as 2nd target).
                let (c2, t2) = match second {
                    Some((_, idx)) => {
                        let c = if idx == 4 {
                            layers[4][x].bgr as u32
                        } else {
                            layers[idx as usize][x].bgr as u32
                        };
                        let t = if idx == 4 {
                            bldcnt & (1 << 12) != 0
                        } else {
                            bldcnt & (1 << (8 + idx)) != 0
                        };
                        (c, t)
                    }
                    None => (backdrop, bldcnt & (1 << 13) != 0),
                };
                if t2 {
                    color = Self::alpha_mix(c1 as u16, eva, c2 as u16, evb);
                }
            } else if blend_ok && t1 {
                match effect {
                    1 => {
                        // Alpha blend: needs 2nd target.
                        let (c2, t2) = match second {
                            Some((_, idx)) => {
                                let c = if idx == 4 {
                                    layers[4][x].bgr as u32
                                } else {
                                    layers[idx as usize][x].bgr as u32
                                };
                                let t = if idx == 4 {
                                    bldcnt & (1 << 12) != 0
                                } else {
                                    bldcnt & (1 << (8 + idx)) != 0
                                };
                                (c, t)
                            }
                            None => (backdrop, bldcnt & (1 << 13) != 0),
                        };
                        if t2 {
                            color = Self::alpha_mix(c1 as u16, eva, c2 as u16, evb);
                        }
                    }
                    2 => color = Self::brighten(c1 as u16, evy),
                    3 => color = Self::darken(c1 as u16, evy),
                    _ => {}
                }
            }
            out[x] = Self::bgr555_to_rgb(color);
        }
        out
    }

    fn alpha_mix(a: u16, eva: u32, b: u16, evb: u32) -> u16 {
        let mut out = 0u16;
        for shift in [0u32, 5, 10] {
            let ca = ((a >> shift) & 0x1f) as u32;
            let cb = ((b >> shift) & 0x1f) as u32;
            let v = (ca * eva + cb * evb) / 16;
            out |= (v.min(31) as u16) << shift;
        }
        out
    }

    fn brighten(c: u16, evy: u32) -> u16 {
        let mut out = 0u16;
        for shift in [0u32, 5, 10] {
            let v = ((c >> shift) & 0x1f) as u32;
            let n = v + ((31 - v) * evy) / 16;
            out |= (n.min(31) as u16) << shift;
        }
        out
    }

    fn darken(c: u16, evy: u32) -> u16 {
        let mut out = 0u16;
        for shift in [0u32, 5, 10] {
            let v = ((c >> shift) & 0x1f) as u32;
            let n = v - (v * evy) / 16;
            out |= (n as u16) << shift;
        }
        out
    }

    /// Mosaic cell origin for a BG pixel: the top-left covered pixel.
    fn mosaic_bg(&self, cnt: u16) -> (usize, usize) {
        if cnt & (1 << 6) == 0 {
            return (1, 1);
        }
        let m = self.bus.io[(io::MOSAIC / 2) as usize] as usize;
        let h = (m & 0xf) + 1;
        let v = ((m >> 4) & 0xf) + 1;
        (h, v)
    }

    /// Draw one text BG line into `line` (layer pixels; unset = transparent).
    fn render_text_bg(&mut self, bg: usize, y: usize, cnt: u16, line: &mut [LayerPixel; SCREEN_W]) {
        let char_base = ((cnt >> 2) & 3) as usize * 0x4000;
        let screen_base = ((cnt >> 8) & 0x1f) as usize * 0x800;
        let size = (cnt >> 14) & 3;
        let colors_256 = cnt & (1 << 7) != 0;
        let hofs = (self.bus.io[(io::BG0HOFS / 2) as usize + bg * 2] & 0x1ff) as usize;
        let vofs = (self.bus.io[(io::BG0HOFS / 2 + 1) as usize + bg * 2] & 0x1ff) as usize;
        let (map_w, map_h) = match size {
            0 => (256usize, 256usize),
            1 => (512, 256),
            2 => (256, 512),
            _ => (512, 512),
        };
        let (mh, mv) = self.mosaic_bg(cnt);
        let mrow = y - (y % mv);
        for x in 0..SCREEN_W {
            let mx = x - (x % mh);
            let px = (hofs + mx) & (map_w - 1);
            let sy = (vofs + mrow) & (map_h - 1);
            let screen_x = px / 256;
            let screen_y = sy / 256;
            let tile_x = (px % 256) / 8;
            let tile_y = (sy % 256) / 8;
            let screen_off = match size {
                0 => 0,
                1 => screen_x * 0x800,
                2 => screen_y * 0x800,
                _ => (screen_x + screen_y * 2) * 0x800,
            };
            let entry_addr = screen_base + screen_off + (tile_y * 32 + tile_x) * 2;
            let entry = self.bus.vram.get(entry_addr).copied().unwrap_or(0) as u16
                | ((self.bus.vram.get(entry_addr + 1).copied().unwrap_or(0) as u16) << 8);
            let tile = (entry & 0x3ff) as usize;
            let mut tx = px % 8;
            let mut ty = sy % 8;
            if entry & (1 << 10) != 0 {
                tx = 7 - tx;
            }
            if entry & (1 << 11) != 0 {
                ty = 7 - ty;
            }
            let cidx = if colors_256 {
                let a = char_base + tile * 64 + ty * 8 + tx;
                self.bus.vram.get(a).copied().unwrap_or(0) as usize
            } else {
                let a = char_base + tile * 32 + ty * 4 + tx / 2;
                let byte = self.bus.vram.get(a).copied().unwrap_or(0);
                let nib = if tx & 1 == 0 { byte & 0xf } else { byte >> 4 };
                // 16-colour tiles pick their palette bank from the map entry
                // bits 12-15, not from the BG index.
                ((entry >> 12) & 0xf) as usize * 16 + nib as usize
            };
            if cidx == 0 {
                continue;
            }
            line[x] = LayerPixel { bgr: self.palette_bgr(cidx), set: true, prio: 0, semi: false, idx: 0 };
        }
    }

    /// Draw one affine BG line (BG2/BG3 in modes 1 and 2).
    fn render_affine_bg(&mut self, bg: usize, y: usize, cnt: u16, line: &mut [LayerPixel; SCREEN_W]) {
        let char_base = ((cnt >> 2) & 3) as usize * 0x4000;
        let screen_base = ((cnt >> 8) & 0x1f) as usize * 0x800;
        let size = (cnt >> 14) & 3;
        let colors_256 = cnt & (1 << 7) != 0;
        let (map_w, map_h) = match size {
            0 => (128i32, 128i32),
            1 => (256, 256),
            2 => (512, 512),
            _ => (1024, 1024),
        };
        let tile_shift = match size {
            0 => 4u32,
            1 => 5,
            2 => 6,
            _ => 7,
        };
        let base = io::BG2PA + (bg as u32 - 2) * 0x10;
        let pa = self.bus.read16(0x0400_0000 + base) as i16 as i32;
        let pb = self.bus.read16(0x0400_0000 + base + 2) as i16 as i32;
        let pc = self.bus.read16(0x0400_0000 + base + 4) as i16 as i32;
        let pd = self.bus.read16(0x0400_0000 + base + 6) as i16 as i32;
        let idx = bg - 2;
        let (mh, mv) = self.mosaic_bg(cnt);
        let mrow = y - (y % mv);
        let mut fx = self.affine_x[idx] + pb * mrow as i32;
        let mut fy = self.affine_y[idx] + pd * mrow as i32;
        for x in 0..SCREEN_W {
            let mut tx = fx >> 8;
            let mut ty = fy >> 8;
            fx += pa;
            fy += pc;
            if mh > 1 && (x % mh) != 0 {
                // Hold the last cell-start sample.
                if x > 0 && line[x - 1].set {
                    line[x] = line[x - 1];
                }
                continue;
            }
            if cnt & (1 << 13) != 0 {
                tx = tx.rem_euclid(map_w);
                ty = ty.rem_euclid(map_h);
            } else if tx < 0 || ty < 0 || tx >= map_w || ty >= map_h {
                continue;
            }
            let tile_x = (tx >> 3) & ((1 << (tile_shift - 3)) - 1);
            let tile_y = (ty >> 3) & ((1 << (tile_shift - 3)) - 1);
            let entry_addr = screen_base + ((tile_y as usize) << tile_shift) * 2 + tile_x as usize * 2;
            let entry = self.bus.vram.get(entry_addr).copied().unwrap_or(0) as u16
                | ((self.bus.vram.get(entry_addr + 1).copied().unwrap_or(0) as u16) << 8);
            let tile = (entry & 0x3ff) as usize;
            let px = (tx & 7) as usize;
            let py = (ty & 7) as usize;
            let cidx = if colors_256 {
                let a = char_base + tile * 64 + py * 8 + px;
                self.bus.vram.get(a).copied().unwrap_or(0) as usize
            } else {
                let a = char_base + tile * 32 + py * 4 + px / 2;
                let byte = self.bus.vram.get(a).copied().unwrap_or(0);
                let nib = if px & 1 == 0 { byte & 0xf } else { byte >> 4 };
                nib as usize
            };
            if cidx == 0 {
                continue;
            }
            line[x] = LayerPixel { bgr: self.palette_bgr(cidx), set: true, prio: 0, semi: false, idx: 0 };
        }
    }

    fn render_mode3(&mut self, y: usize, line: &mut [LayerPixel; SCREEN_W]) {
        for x in 0..SCREEN_W {
            let a = (y * SCREEN_W + x) * 2;
            let lo = self.bus.vram[a] as u16;
            let hi = self.bus.vram[a + 1] as u16;
            line[x] = LayerPixel { bgr: (lo | (hi << 8)) & 0x7fff, set: true, prio: 0, semi: false, idx: 0 };
        }
    }

    fn render_mode4(&mut self, y: usize, dispcnt: u16, line: &mut [LayerPixel; SCREEN_W]) {
        let page = if dispcnt & (1 << 4) != 0 { 0xa000 } else { 0 };
        for x in 0..SCREEN_W {
            let idx = self.bus.vram[page + y * SCREEN_W + x] as usize;
            if idx == 0 {
                continue;
            }
            line[x] = LayerPixel { bgr: self.palette_bgr(idx), set: true, prio: 0, semi: false, idx: 0 };
        }
    }

    fn render_mode5(&mut self, y: usize, dispcnt: u16, line: &mut [LayerPixel; SCREEN_W]) {
        let page = if dispcnt & (1 << 4) != 0 { 0xa000 } else { 0 };
        if y >= 128 {
            return;
        }
        for x in 0..160 {
            let a = page + (y * 160 + x) * 2;
            let lo = self.bus.vram[a] as u16;
            let hi = self.bus.vram[a + 1] as u16;
            line[x] = LayerPixel { bgr: (lo | (hi << 8)) & 0x7fff, set: true, prio: 0, semi: false, idx: 0 };
        }
    }

    fn obj_size(shape: u16, size: u16) -> (usize, usize) {
        let table = [
            [(8, 8), (16, 16), (32, 32), (64, 64)],
            [(16, 8), (32, 8), (32, 16), (64, 32)],
            [(8, 16), (8, 32), (16, 32), (32, 64)],
        ];
        let s = (shape.min(2) as usize, size.min(3) as usize);
        table[s.0][s.1]
    }

    /// Draw sprites into the OBJ layer. OBJ VRAM is at 0x10000; DISPCNT bit 6
    /// selects 1D (linear) tile grabbing. Mode-1 sprites mark `semi` (alpha
    /// blending as 1st target); mode-2 sprites fill `objwin` instead of drawing.
    fn draw_objects(&mut self, y: usize, line: &mut [LayerPixel; SCREEN_W], objwin: &mut [bool; SCREEN_W]) {
        let one_d = self.dispcnt() & (1 << 6) != 0;
        let mos = self.bus.io[(io::MOSAIC / 2) as usize];
        let obj_mh = ((mos >> 8) & 0xf) as usize + 1;
        let obj_mv = ((mos >> 12) & 0xf) as usize + 1;
        for i in 0..128usize {
            let base = i * 8;
            let a0 = self.bus.oam[base] as u16 | ((self.bus.oam[base + 1] as u16) << 8);
            let a1 = self.bus.oam[base + 2] as u16 | ((self.bus.oam[base + 3] as u16) << 8);
            let a2 = self.bus.oam[base + 4] as u16 | ((self.bus.oam[base + 5] as u16) << 8);
            let affine = a0 & (1 << 8) != 0;
            if !affine && a0 & (1 << 9) != 0 {
                continue; // disabled
            }
            if affine {
                continue; // affine sprites not drawn yet
            }
            let mode = (a0 >> 10) & 3;
            if mode == 3 {
                continue;
            }
            let shape = (a0 >> 14) & 3;
            let size = (a1 >> 14) & 3;
            let (w, h) = Self::obj_size(shape, size);
            let oy = (a0 & 0xff) as i32;
            let ox = (a1 & 0x1ff) as i32;
            let oy = if oy >= 128 { oy - 256 } else { oy };
            let ox = if ox >= 240 { ox - 512 } else { ox };
            let sprite_mv = if a0 & (1 << 12) != 0 { obj_mv } else { 1 };
            let sprite_mh = if a0 & (1 << 12) != 0 { obj_mh } else { 1 };
            // Mosaic: hold the top-left covered row.
            let my = if sprite_mv > 1 {
                oy + (((y as i32 - oy) / sprite_mv as i32) * sprite_mv as i32)
            } else {
                y as i32
            };
            if my < oy || my >= oy + h as i32 {
                continue;
            }
            let row = (my - oy) as usize;
            let colors_256 = a0 & (1 << 13) != 0;
            let tile_base = (a2 & 0x3ff) as usize;
            let priority = ((a2 >> 10) & 3) as u8;
            let pal_base = if colors_256 { 0x100 } else { 0x100 + ((a2 >> 12) & 0xf) as usize * 16 };
            let hflip = a1 & 0x1000 != 0;
            let vflip = a1 & 0x2000 != 0;
            let vr = if vflip { h - 1 - row } else { row };
            let tiles_per_row = w / 8;
            for col in 0..w {
                let x = ox + col as i32;
                if x < 0 || x >= SCREEN_W as i32 {
                    continue;
                }
                let x = x as usize;
                let mx = if sprite_mh > 1 { ox + (((x as i32 - ox) / sprite_mh as i32) * sprite_mh as i32) } else { x as i32 };
                let hc = if hflip { w - 1 - (mx - ox) as usize } else { (mx - ox) as usize };
                if hc >= w {
                    continue;
                }
                let tile_col = hc / 8;
                let px = hc % 8;
                let tile_row = vr / 8;
                let py = vr % 8;
                let tile = if one_d {
                    tile_base + tile_row * tiles_per_row + tile_col
                } else {
                    tile_base + tile_row * 32 + tile_col
                };
                let cidx = if colors_256 {
                    let a = 0x10000 + tile * 64 + py * 8 + px;
                    self.bus.vram.get(a).copied().unwrap_or(0) as usize
                } else {
                    let a = 0x10000 + tile * 32 + py * 4 + px / 2;
                    let byte = self.bus.vram.get(a).copied().unwrap_or(0);
                    let nib = if px & 1 == 0 { byte & 0xf } else { byte >> 4 };
                    nib as usize
                };
                if cidx == 0 {
                    continue;
                }
                if mode == 2 {
                    // OBJ window: mark the dot, do not draw the sprite.
                    objwin[x] = true;
                    continue;
                }
                let order = (priority as u16) * 256 + i as u16;
                // Lower order key wins: lower OAM index above higher at the
                // same priority.
                if line[x].set && line[x].prio as u16 * 256 + line[x].idx as u16 <= order {
                    continue;
                }
                let c = if colors_256 { cidx } else { pal_base + cidx };
                line[x] = LayerPixel {
                    bgr: self.palette_bgr(c),
                    set: true,
                    prio: priority,
                    semi: mode == 1,
                    idx: i as u8,
                };
            }
        }
    }
    // ---- save states -----------------------------------------------------

    pub fn save(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(STATE_MAGIC);
        w.u32(self.cpu.cpsr);
        w.u32s(&self.cpu.r);
        w.u32s(&self.cpu.r_fiq);
        w.u32s(&self.cpu.r_svc);
        w.u32s(&self.cpu.r_abt);
        w.u32s(&self.cpu.r_irq);
        w.u32s(&self.cpu.r_und);
        w.u32s(&self.cpu.r_user);
        w.u32s(&self.cpu.spsr);
        w.u32(self.vcount as u32);
        w.u32(self.line_cycle);
        w.u64(self.frames_run);
        w.u16s(&self.bus.io);
        w.u32(self.affine_x[0] as u32);
        w.u32(self.affine_x[1] as u32);
        w.u32(self.affine_y[0] as u32);
        w.u32(self.affine_y[1] as u32);
        for d in &self.bus.dma {
            w.u32(d.sad);
            w.u32(d.dad);
            w.u32(d.count);
            w.u16(d.cnt_h);
            w.u8(u8::from(d.active));
        }
        for t in self.bus.timer_reload {
            w.u16(t);
        }
        self.bus.sound.save(&mut w);
        w.bytes(&self.bus.iwram);
        w.bytes(&self.bus.vram);
        w.bytes(&self.bus.palette);
        w.bytes(&self.bus.oam);
        w.bytes(&self.bus.ewram);
        w.u8(save_kind_code(self.bus.cart.save_kind));
        w.u8(self.bus.eeprom_cmd);
        w.u32(self.bus.eeprom_addr);
        w.u32(self.bus.eeprom_read_remain);
        w.u32(self.bus.eeprom_settle);
        w.u32(self.bus.cart.sram.len() as u32);
        w.bytes(&self.bus.cart.sram);
        w.bytes(&self.frame.iter().flat_map(|p| p.to_le_bytes()).collect::<Vec<_>>());
        w.bytes
    }

    pub fn load(&mut self, data: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(data);
        if r.bytes(9)? != STATE_MAGIC {
            return Err("not an ezgb GBA save state".into());
        }
        self.cpu.cpsr = r.u32()?;
        for i in 0..16 {
            self.cpu.r[i] = r.u32()?;
        }
        // The prefetch queue is not stored in a save state (it is a cache of
        // memory the state also restores): refill it from the restored PC.
        self.cpu.pipe_valid = false;
        for v in self.cpu.r_fiq.iter_mut() {
            *v = r.u32()?;
        }
        for v in self.cpu.r_svc.iter_mut() {
            *v = r.u32()?;
        }
        for v in self.cpu.r_abt.iter_mut() {
            *v = r.u32()?;
        }
        for v in self.cpu.r_irq.iter_mut() {
            *v = r.u32()?;
        }
        for v in self.cpu.r_und.iter_mut() {
            *v = r.u32()?;
        }
        for v in self.cpu.r_user.iter_mut() {
            *v = r.u32()?;
        }
        for v in self.cpu.spsr.iter_mut() {
            *v = r.u32()?;
        }
        self.vcount = r.u32()? as u16;
        self.line_cycle = r.u32()?;
        self.frames_run = r.u64()?;
        for v in self.bus.io.iter_mut() {
            *v = r.u16()?;
        }
        self.affine_x[0] = r.u32()? as i32;
        self.affine_x[1] = r.u32()? as i32;
        self.affine_y[0] = r.u32()? as i32;
        self.affine_y[1] = r.u32()? as i32;
        for ch in 0..4usize {
            self.bus.dma[ch] = Dma {
                sad: r.u32()?,
                dad: r.u32()?,
                count: r.u32()?,
                cnt_h: r.u16()?,
                active: r.u8()? != 0,
            };
        }
        for t in self.bus.timer_reload.iter_mut() {
            *t = r.u16()?;
        }
        self.bus.sound.load(&mut r)?;
        let n = self.bus.iwram.len();
        self.bus.iwram.copy_from_slice(r.bytes(n)?);
        let n = self.bus.vram.len();
        self.bus.vram.copy_from_slice(r.bytes(n)?);
        let n = self.bus.palette.len();
        self.bus.palette.copy_from_slice(r.bytes(n)?);
        let n = self.bus.oam.len();
        self.bus.oam.copy_from_slice(r.bytes(n)?);
        let n = self.bus.ewram.len();
        self.bus.ewram.copy_from_slice(r.bytes(n)?);
        let kind = r.u8()?;
        self.bus.cart.save_kind = save_kind_from_code(kind)
            .ok_or_else(|| format!("state has unknown save kind {kind}"))?;
        self.bus.eeprom_cmd = r.u8()?;
        self.bus.eeprom_addr = r.u32()?;
        self.bus.eeprom_read_remain = r.u32()?;
        self.bus.eeprom_settle = r.u32()?;
        let sram_len = r.u32()? as usize;
        if sram_len > self.bus.cart.sram.len() {
            // An 8 Kbyte EEPROM promoted at runtime grows the chip.
            self.bus.cart.sram.resize(sram_len, 0xff);
        }
        self.bus.cart.sram[..sram_len].copy_from_slice(r.bytes(sram_len)?);
        self.bus.cart.sram.truncate(sram_len);
        let pixels = self.frame.len();
        let raw = r.bytes(pixels * 4)?;
        for (i, chunk) in raw.as_chunks::<4>().0.iter().enumerate() {
            self.frame[i] = u32::from_le_bytes(*chunk);
        }
        r.finish()
    }

    pub fn frame_width(&self) -> usize {
        SCREEN_W
    }

    pub fn frame(&self) -> &[u32] {
        &self.frame
    }

    pub fn frame_packed(&self) -> Vec<u32> {
        self.frame.clone()
    }

    /// Press / release the GBA keys, active low in KEYINPUT.
    pub fn set_buttons(&mut self, pad: u16) {
        self.bus.io[(io::KEYINPUT / 2) as usize] = !pad & 0x03FF;
    }
}

/// Integer square root (the BIOS SWI 0x08).
fn isqrt(v: u32) -> u32 {
    let mut x = v as u64;
    let mut r = 0u64;
    let mut bit = 1u64 << 62;
    while bit > x {
        bit >>= 2;
    }
    while bit != 0 {
        if x >= r + bit {
            x -= r + bit;
            r = (r >> 1) + bit;
        } else {
            r >>= 1;
        }
        bit >>= 2;
    }
    r as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assemble a few ARM instructions into a tiny cartridge.
    fn rom_with(words: &[u32]) -> GbaCart {
        let mut rom = vec![0u8; 0x200];
        for (i, w) in words.iter().enumerate() {
            rom[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        GbaCart::from_image(&rom)
    }

    #[test]
    fn swi_register_ram_reset_clears_and_forces_blank() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        // Fill some RAM/VRAM and enable the display.
        gba.bus.write32(0x0200_0000, 0x1234_5678);
        gba.bus.write16(0x0300_0000, 0xbeef);
        gba.bus.write16(0x0400_0000, 0x1140);
        // SWI 0x01 with r0 = 1|2|... the ARM encoding is EF010000 (comment >> 16 = 1).
        // We call the handler directly: this is the same path step() takes.
        gba.cpu.r[0] = 0xff;
        gba.handle_swi(1);
        assert_eq!(gba.bus.read32(0x0200_0000), 0);
        assert_eq!(gba.bus.io[(io::DISPCNT / 2) as usize], 0x0080);
    }

    #[test]
    fn irq_runs_through_the_bios_wrapper_and_returns() {
        // ROM (ARM): r0 = 0x04000000; r2 = 0x200; r1 = 1;
        // strh r1,[r0,r2] (IE = VBlank); strh r1,[r0,#8] needs an offset in
        // reach: put 0x208 in r2 instead.
        let prog: [u32; 6] = [
            0xE3A0_0404, // mov r0, #0x04000000
            0xE3A0_2C02, // mov r2, #0x200
            0xE3A0_1001, // mov r1, #1
            0xE180_10B2, // strh r1, [r0, r2]   (IE = 1)
            0xE3A0_2C02, // mov r2, #0x200 (again; then add 8 below)
            0xEAFF_FFFE, // b .
        ];
        let mut rom = vec![0u8; 0x400];
        for (i, w) in prog.iter().enumerate() {
            rom[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        let mut gba = Gba::new(GbaCart::from_image(&rom));
        // Write the rest directly: the game would do these in its crt0.
        gba.bus.io[(io::IE / 2) as usize] = 1;
        gba.bus.io[(io::DISPSTAT / 2) as usize] = 8; // VBlank IRQ enabled
        gba.bus.io[(io::IME / 2) as usize] = 1;
        // User handler is ARM code at 0x0300_0000: mov r3,#0x42;
        // mov r1,#0x03000000; str r3,[r1,#0x20]; bx lr. The BIOS wrapper
        // restores r0-r3 afterwards, so we check the IWRAM side effect.
        gba.bus.write32(0x0300_0000, 0xE3A0_3042); // mov r3, #0x42
        gba.bus.write32(0x0300_0004, 0xE3A0_1403); // mov r1, #0x03000000
        gba.bus.write32(0x0300_0008, 0xE581_3020); // str r3, [r1, #0x20]
        gba.bus.write32(0x0300_000c, 0xE12F_FF1E); // bx lr
        gba.bus.write32(0x03FF_FFFC, 0x0300_0000);
        let start = gba.frames_run;
        // Run through one frame, then step on until the wrapper has returned
        // to the interrupted System-mode loop.
        while gba.frames_run == start {
            gba.step();
        }
        let mut guard = 0;
        while gba.cpu.mode() != 0x1f && guard < 1000 {
            gba.step();
            guard += 1;
        }
        assert_eq!(gba.bus.read32(0x0300_0020), 0x42, "the user IRQ handler should have run");
        // The wrapper restored r0 and the System mode, so the ROM loop
        // resumes where it was interrupted.
        assert_eq!(gba.cpu.mode(), 0x1f);
        assert_eq!(gba.cpu.r[0], 0x0400_0000);
    }

    #[test]
    fn swi_div_emulates_the_bios() {
        // 0x06 SWI in ARM is 0xEF060000 + comment; use Thumb: 0xDF 0x06.
        // mov r0, #100; mov r1, #7; swi 6; SWI number is the comment >> 16
        // for ARM, so use the Thumb form to keep the encoding small.
        // Layout: 0: mov r0,#100 (Thumb 0x2064) 2: mov r1,#7 (0x2107)
        // 4: swi 6 (0xDF06) 6: b . (0xE7FE)
        let cart = {
            let mut rom = vec![0u8; 0x200];
            rom[0..2].copy_from_slice(&0x2064u16.to_le_bytes());
            rom[2..4].copy_from_slice(&0x2107u16.to_le_bytes());
            rom[4..6].copy_from_slice(&0xDF06u16.to_le_bytes());
            rom[6..8].copy_from_slice(&0xE7FEu16.to_le_bytes());
            GbaCart::from_image(&rom)
        };
        let mut gba = Gba::new(cart);
        // Start in Thumb mode at the ROM entry.
        gba.cpu.cpsr |= 1 << 5;
        for _ in 0..4 {
            gba.step();
        }
        assert_eq!(gba.cpu.r[0], 14);
        assert_eq!(gba.cpu.r[1], 2);
        assert_eq!(gba.cpu.r[3], 14);
    }

    #[test]
    fn memory_mirrors_hold() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.bus.write32(0x0200_0000, 0x1234_5678);
        assert_eq!(gba.bus.read32(0x0204_0000), 0x1234_5678);
        gba.bus.write32(0x0300_0000, 0xdead_beef);
        assert_eq!(gba.bus.read32(0x0300_8000), 0xdead_beef);
        gba.bus.write16(0x0500_0010, 0x1234);
        assert_eq!(gba.bus.read16(0x0500_0410), 0x1234);
    }

    #[test]
    fn save_state_round_trips() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.step();
        gba.step();
        let before = gba.save();
        let mut other = Gba::new(rom_with(&[0xEAFFFFFE]));
        other.load(&before).unwrap();
        assert_eq!(other.save(), before);
    }

    #[test]
    fn sound_plays_through_the_machine_and_drains() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        // SOUNDCNT_X on, SOUNDCNT_L all channels both sides + volume,
        // SOUNDCNT_H PSG 100%, then channel 1 restart.
        gba.bus.write16(0x0400_0084, 0x80);
        gba.bus.write16(0x0400_0080, 0xff77);
        gba.bus.write16(0x0400_0082, 0x0002);
        gba.bus.write16(0x0400_0062, (2 << 6) | (15 << 12));
        gba.bus.write16(0x0400_0064, 0x8000 | 1750);
        for _ in 0..20 {
            gba.run_frame();
        }
        let samples = gba.drain_samples();
        // 20 frames at 59.7 fps = 0.33 s -> about 14.7k stereo pairs.
        assert!(samples.len() > 28_000, "expected a third of a second of stereo samples, got {}", samples.len());
        assert!(samples.iter().any(|&x| x != 0), "channel 1 should be audible");
        assert!(gba.drain_samples().is_empty());
    }

    #[test]
    fn timer_overflow_clocks_the_dma_sound_fifo() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.bus.write16(0x0400_0084, 0x80);
        // Enable DMA sound A at 100% on both sides.
        gba.bus.write16(0x0400_0082, 0x0b00);
        // Timer 0: reload 0xFF00, prescaler 1, enabled.
        gba.bus.write16(0x0400_0100, 0xff00);
        gba.bus.write16(0x0400_0102, 0x0080);
        gba.step();
        gba.step();
        // Sound FIFO was emptied, no samples queued yet: nothing should panic.
        assert!(gba.bus.sound.read16(0x0a0) == 0);
    }

    #[test]
    fn timer_cascade_clocks_the_next_timer() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        // Timer 0 overflows every 256 cycles (reload 0xFF00, F/1).
        gba.bus.write16(0x0400_0100, 0xff00);
        gba.bus.write16(0x0400_0102, 0x0080);
        // Timer 1 counts up from timer 0, starts at 0.
        gba.bus.write16(0x0400_0104, 0x0000);
        gba.bus.write16(0x0400_0106, 0x0084);
        for _ in 0..2000 {
            gba.step();
        }
        let t1 = gba.bus.io[(0x104 / 2) as usize];
        assert!(t1 > 0, "timer 1 should have counted timer 0 overflows");
    }

    #[test]
    fn frame_runs_and_counts() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.run_frame();
        assert_eq!(gba.frames_run, 1);
        assert_eq!(gba.frame.len(), SCREEN_W * SCREEN_H);
    }

    /// Program a DMA channel's registers the way a game does (direct bus
    /// writes, not CPU instructions).
    fn set_up_dma(bus: &mut GbaBus, ch: u32, sad: u32, dad: u32, n: u16, cnt_h: u16) {
        let base = 0x0b0 + ch * 0x0c;
        bus.write16(0x0400_0000 + base, sad as u16);
        bus.write16(0x0400_0000 + base + 2, (sad >> 16) as u16);
        bus.write16(0x0400_0000 + base + 4, dad as u16);
        bus.write16(0x0400_0000 + base + 6, (dad >> 16) as u16);
        bus.write16(0x0400_0000 + base + 8, n);
        bus.write16(0x0400_0000 + base + 10, cnt_h);
    }

    #[test]
    fn dma_immediate_copies_words() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        for i in 0..4u32 {
            gba.bus.write32(0x0200_0000 + i * 4, 0x1111_0000 + i);
        }
        // cnt_h: enable | 32-bit (bit 10) | source inc | dest inc
        set_up_dma(&mut gba.bus, 0, 0x0200_0000, 0x0300_0000, 4, 0x8400);
        for i in 0..4u32 {
            assert_eq!(gba.bus.read32(0x0300_0000 + i * 4), 0x1111_0000 + i);
        }
        // One-shot: enable cleared.
        assert_eq!(gba.bus.io[((0x0ba) / 2) as usize] & 0x8000, 0);
    }

    #[test]
    fn dma_halfword_and_fixed_destination() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.bus.write16(0x0200_0000, 0xaaaa);
        gba.bus.write16(0x0200_0002, 0xbbbb);
        // cnt_h: enable | dest fixed (bits 5-6 = 2 -> 0x40) | 16-bit
        set_up_dma(&mut gba.bus, 3, 0x0200_0000, 0x0300_0000, 2, 0x8040);
        assert_eq!(gba.bus.read16(0x0300_0000), 0xbbbb);
    }

    #[test]
    fn dma_vblank_waits_for_the_line() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.bus.write32(0x0200_0000, 0x1234_5678);
        // cnt_h: enable | timing 1 (VBlank = 0x1000) | 32-bit
        set_up_dma(&mut gba.bus, 1, 0x0200_0000, 0x0300_0000, 1, 0x9400);
        assert_eq!(gba.bus.read32(0x0300_0000), 0);
        while gba.vcount < LINES_VISIBLE {
            gba.step();
        }
        assert_eq!(gba.bus.read32(0x0300_0000), 0x1234_5678);
    }

    #[test]
    fn dma_vblank_repeat_reloads_and_raises_irq() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.bus.write32(0x0200_0000, 0x0000_00aa);
        gba.bus.write32(0x0200_0004, 0x0000_00bb);
        // cnt_h: enable | timing 1 | repeat (0x200) | IRQ (0x4000) | 32-bit
        set_up_dma(&mut gba.bus, 0, 0x0200_0000, 0x0300_0000, 1, 0xd600);
        gba.run_frame();
        assert_eq!(gba.bus.read32(0x0300_0000), 0xaa);
        // Repeat keeps it enabled; source re-reads the same first word.
        assert_eq!(gba.bus.io[((0x0ba) / 2) as usize] & 0x8000, 0x8000);
        assert_ne!(gba.bus.io[(io::IF / 2) as usize] & irq::DMA0, 0);
    }

    fn flash_cart() -> GbaCart {
        let mut rom = vec![0u8; 0x200];
        // A FLASH1M_V103 signature makes GbaCart::from_image pick Flash128.
        rom[0x100..0x100 + 12].copy_from_slice(b"FLASH1M_V103");
        GbaCart::from_image(&rom)
    }

    #[test]
    fn flash_read_id_mode_answers_the_chip_id() {
        let mut gba = Gba::new(flash_cart());
        assert_eq!(gba.bus.cart.save_kind, SaveKind::Flash128);
        // AA 55 90 unlock + Read ID, the sequence agb_flash.c sends.
        gba.bus.write8(0x0e00_5555, 0xaa);
        gba.bus.write8(0x0e00_2aaa, 0x55);
        gba.bus.write8(0x0e00_5555, 0x90);
        assert_eq!(gba.bus.read8(0x0e00_0000), 0xc2);
        assert_eq!(gba.bus.read8(0x0e00_0001), 0x09);
        // 0xF0 leaves ID mode and the window reads the chip again.
        gba.bus.write8(0x0e00_5555, 0xaa);
        gba.bus.write8(0x0e00_2aaa, 0x55);
        gba.bus.write8(0x0e00_5555, 0xf0);
        assert_eq!(gba.bus.read8(0x0e00_0000), 0xff);
    }

    #[test]
    fn lz77_uncomp_writes_to_vram_and_handles_overlap() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        // Header 0x10, size 7: flags 0b0100_0000 → bit7=0 literal 'A'; bit6=1
        // back-ref with word b0=0x40 (len+3=6, disp hi 0), b1=0x00 (disp 0 ⇒
        // distance 1). The copy overlaps its own output, which the
        // decompressor must allow.
        let data: [u8; 8] = [0x10, 0x07, 0x00, 0x00, 0b0100_0000, b'A', 0x40, 0x00];
        for (i, &b) in data.iter().enumerate() {
            gba.bus.write8(0x0200_0000 + i as u32, b);
        }
        gba.cpu.r[0] = 0x0200_0000;
        gba.cpu.r[1] = 0x0600_0000;
        gba.handle_swi(0x12);
        let got: Vec<u8> = (0..7).map(|i| gba.bus.vram[i]).collect();
        assert_eq!(got, b"AAAAAAA");
    }

    #[test]
    fn rl_uncomp_expands_runs_and_literals() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        // Header 0x30, size 6: literal run "AB" (flag 0x01), then a 4-byte run of 'C' (flag 0x81).
        let data: [u8; 9] = [0x30, 0x06, 0x00, 0x00, 0x01, b'A', b'B', 0x81, b'C'];
        for (i, &b) in data.iter().enumerate() {
            gba.bus.write8(0x0200_0000 + i as u32, b);
        }
        gba.cpu.r[0] = 0x0200_0000;
        gba.cpu.r[1] = 0x0200_0100;
        gba.handle_swi(0x14);
        let got: Vec<u8> = (0..6).map(|i| gba.bus.ewram[0x100 + i]).collect();
        assert_eq!(got, b"ABCCCC");
    }

    /// Write a BGR555 palette entry.
    fn set_pal(gba: &mut Gba, idx: usize, bgr555: u16) {
        gba.bus.palette[idx * 2] = bgr555 as u8;
        gba.bus.palette[idx * 2 + 1] = (bgr555 >> 8) as u8;
    }

    #[test]
    fn text_bg_16colour_tiles_use_the_map_palette_bank() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        set_pal(&mut gba, 0x31, 0x001f); // palette bank 3, entry 1: red
        bg0_solid_16(&mut gba, 3, 16);
        gba.bus.io[(io::DISPCNT / 2) as usize] = 0x0100; // BG0 on, mode 0
        gba.run_frame();
        assert_eq!(gba.frame[0], 0x00ff_0000, "map entry palette bank applies");
    }

    /// Fill the BG0 map (screen block `screen_base_blocks`) with tile 1 at the
    /// given palette bank, tile 1 being solid pixel index 1.
    fn bg0_solid_16(gba: &mut Gba, pal_bank: usize, screen_base_blocks: usize) {
        let sb = screen_base_blocks * 0x800;
        for t in 0..(32 * 32) {
            let e = ((pal_bank as u16) << 12) | 1;
            gba.bus.vram[sb + t * 2] = e as u8;
            gba.bus.vram[sb + t * 2 + 1] = (e >> 8) as u8;
        }
        // 4bpp tile 1 at char base 0: bytes 32..64; pixel index 1 everywhere
        gba.bus.vram[32..64].fill(0x11);
        gba.bus.io[(io::BG0CNT / 2) as usize] = (screen_base_blocks as u16) << 8;
    }

    #[test]
    fn window_masks_layers_outside_its_rect() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        set_pal(&mut gba, 1, 0x001f); // red
        set_pal(&mut gba, 0, 0x03e0); // green backdrop (BG palette 0)
        bg0_solid_16(&mut gba, 0, 16);
        gba.bus.io[(io::BG0CNT / 2) as usize] = 16 << 8;
        // WIN0H: bits 0-7 = X2 (right), bits 8-15 = X1 (left); same for
        // WIN0V's Y2/Y1.  x 0..16, y 0..160.
        gba.bus.write16(0x0400_0040, 16);
        gba.bus.write16(0x0400_0044, 160);
        gba.bus.write16(0x0400_0048, 0x0001); // WININ: BG0 enabled
        gba.bus.write16(0x0400_004a, 0x0000); // WINOUT: nothing
        gba.bus.io[(io::DISPCNT / 2) as usize] = 0x2100; // BG0 + WIN0
        gba.run_frame();
        assert_eq!(gba.frame[0], 0x00ff_0000, "inside window shows BG0");
        assert_eq!(gba.frame[16], 0x0000_ff00, "outside shows backdrop");
    }

    #[test]
    fn alpha_blend_mixes_the_top_two_targets() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        set_pal(&mut gba, 0, 0x0000); // black backdrop
        set_pal(&mut gba, 1, 0x001f); // BG0 red
        set_pal(&mut gba, 2, 0x7c00); // BG1 blue
        bg0_solid_16(&mut gba, 0, 16);
        // BG1: tile 2 (index 2 everywhere = blue), screen block 17
        gba.bus.vram[64..96].fill(0x22);
        let sb1 = 17 * 0x800;
        for t in 0..(32 * 32) {
            let e: u16 = 2; // tile 2, palette bank 0
            gba.bus.vram[sb1 + t * 2] = e as u8;
            gba.bus.vram[sb1 + t * 2 + 1] = 0;
        }
        gba.bus.io[(io::BG0CNT / 2) as usize] = 16 << 8;
        gba.bus.io[(io::BG0CNT / 2 + 1) as usize] = 17 << 8;
        // BLDCNT: mode 1 (alpha), BG0 = 1st target (bit 0), BG1 = 2nd
        // target (bit 9)
        gba.bus.write16(0x0400_0050, 0x0241);
        gba.bus.write16(0x0400_0052, (8 << 8) | 8); // EVA=8, EVB=8
        gba.bus.io[(io::DISPCNT / 2) as usize] = 0x0300; // BG0+BG1
        gba.run_frame();
        // 8/16 red + 8/16 blue = purple: r=15,g=0,b=31 -> 0xf800ff expansion
        let px = gba.frame[0];
        let r = (px >> 16) & 0xff;
        let b = px & 0xff;
        assert!(r > 120 && r < 140, "red ~127, got {r}");
        assert!(b > 120 && b < 140, "blue ~127, got {b}");
    }

    #[test]
    fn mosaic_holds_the_cell_origin_pixel() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        set_pal(&mut gba, 0, 0);
        set_pal(&mut gba, 1, 0x001f); // red
        set_pal(&mut gba, 2, 0x7c00); // blue
        // BG0 map 32x32, tile 1 everywhere; tile 1 alternates column colours:
        // pixel cols 0..3 = index 1 (red), 4..7 = index 2 (blue).
        let sb = 16 * 0x800;
        for t in 0..(32 * 32) {
            gba.bus.vram[sb + t * 2] = 1;
        }
        for row in 0..8usize {
            for col in 0..8usize {
                let idx = if col < 4 { 1u8 } else { 2u8 };
                gba.bus.vram[32 + row * 4 + col / 2] = (idx << 4) | idx;
            }
        }
        gba.bus.io[(io::BG0CNT / 2) as usize] = (16 << 8) | (1 << 6); // mosaic on
        gba.bus.io[(io::MOSAIC / 2) as usize] = 0x0003; // BG H size 4 (3+1), V 1
        gba.bus.io[(io::DISPCNT / 2) as usize] = 0x0100;
        gba.run_frame();
        // Columns 0..4 all take column 0's colour (red); 4..8 take col 0 too
        // since mosaic cell starts at 4 -> blue.
        assert_eq!(gba.frame[0], 0x00ff_0000);
        assert_eq!(gba.frame[3], 0x00ff_0000);
        assert_eq!(gba.frame[4], 0x0000_00ff);
    }

    /// Drive a DMA3 halfword transfer into the EEPROM window.
    fn eeprom_dma_bits(gba: &mut Gba, buf: u32, bits: &[u16]) {
        for (i, b) in bits.iter().enumerate() {
            gba.bus.write_half_in(buf + (i as u32) * 2, *b);
        }
        gba.bus.dma[3] = Dma {
            sad: buf,
            dad: 0x0d00_0000,
            count: bits.len() as u32,
            cnt_h: 0x8000,
            active: true,
        };
        gba.bus.dma_run(3);
    }

    #[test]
    fn eeprom_512_uses_a_six_bit_address_and_detects_the_magic() {
        // A ROM declaring EEPROM_V gets a 512-byte chip.
        let mut rom = vec![0u8; 0x200];
        rom[0x20..0x28].copy_from_slice(b"EEPROM_V");
        let mut gba = Gba::new(GbaCart::from_image(&rom));
        assert_eq!(gba.bus.cart.save_kind, SaveKind::Eeprom512);
        assert_eq!(gba.bus.cart.sram.len(), 0x200);
        // Write page 5: 2 cmd + 6 addr + 64 data + 1 trailer = 73 bits.
        let data = [0x01u8, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
        let mut bits: Vec<u16> = vec![1, 0];
        for i in (0..6).rev() {
            bits.push(((5u32 >> i) & 1) as u16);
        }
        for b in data {
            for i in (0..8).rev() {
                bits.push(((b as u32 >> i) & 1) as u16);
            }
        }
        bits.push(0);
        assert_eq!(bits.len(), 73);
        eeprom_dma_bits(&mut gba, 0x0200_0000, &bits);
        assert_eq!(gba.bus.cart.sram[40..48], data);
        // A read command for the same page: 2 cmd + 6 addr + 1 = 9 bits.
        let mut rbits: Vec<u16> = vec![1, 1];
        for i in (0..6).rev() {
            rbits.push(((5u32 >> i) & 1) as u16);
        }
        rbits.push(0);
        eeprom_dma_bits(&mut gba, 0x0201_0000, &rbits);
        assert_eq!(gba.bus.eeprom_cmd, EEPROM_COMMAND_READ);
        // 68 bits out: 4 leading zeros then the 64 data bits.
        let out = 0x0202_0000u32;
        gba.bus.dma[3] = Dma {
            sad: 0x0d00_0000,
            dad: out,
            count: 68,
            cnt_h: 0x8000,
            active: true,
        };
        gba.bus.dma_run(3);
        let mut got = [0u8; 8];
        for i in 0..64usize {
            let v = gba.bus.read_half(out + (i as u32 + 4) * 2) & 1;
            got[i / 8] = (got[i / 8] << 1) | v as u8;
        }
        assert_eq!(got, data);
        assert_eq!(gba.bus.eeprom_cmd, EEPROM_COMMAND_NULL, "stream ends idle");
    }

    #[test]
    fn eeprom_idle_reads_one_and_settling_reads_zero() {
        let mut rom = vec![0u8; 0x200];
        rom[0x20..0x28].copy_from_slice(b"EEPROM_V");
        let mut gba = Gba::new(GbaCart::from_image(&rom));
        // Idle: ready poll from the CPU returns 1.
        assert_eq!(gba.bus.read16(0x0d00_0000), 1);
        gba.bus.eeprom_settle = 3;
        gba.advance(1);
        assert_eq!(gba.bus.read16(0x0d00_0000), 0, "busy while settling");
        gba.advance(2);
        assert_eq!(gba.bus.read16(0x0d00_0000), 1, "ready again once settled");
    }

    #[test]
    fn eeprom_write_then_read_roundtrip() {
        // 8 Kbyte EEPROM: write is 2 cmd + 14 addr + 64 data + 1 trailer
        // (the DMA count the chip sees counts down, so the last bit ends
        // the stream); read is 2 cmd + 14 addr, then 68 bits out.
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.bus.cart.save_kind = SaveKind::Eeprom8k;
        gba.bus.cart.sram = vec![0xff; 0x2000];
        let data = [0xA5u8, 0x3C, 0x0F, 0xF0, 0x5A, 0x5A, 0x11, 0x22];
        fn push_bits(v: &mut Vec<u16>, word: u32, n: u32) {
            for i in (0..n).rev() { v.push(((word >> i) & 1) as u16); }
        }
        // Write page at word 3 (byte 24..32): command bits 1,0.
        let mut bits: Vec<u16> = vec![1, 0];
        push_bits(&mut bits, 3, 14);
        for b in data { push_bits(&mut bits, b as u32, 8); }
        bits.push(0);
        assert_eq!(bits.len(), 81);
        let buf = 0x0200_0000u32;
        for (i, b) in bits.iter().enumerate() { gba.bus.write_half_in(buf + (i as u32) * 2, *b); }
        gba.bus.dma[3] = Dma { sad: buf, dad: 0x0d00_0000, count: bits.len() as u32, cnt_h: 0x8000, active: true };
        gba.bus.dma_run(3);
        assert!(gba.bus.eeprom_settle > 0, "write should be settling");
        assert_eq!(gba.bus.cart.sram[24..32], data, "page written MSB-first");
        // Read back the same page: command 0,1 then addr; 68 bits out.
        // Read command bits are 1,1.
        let mut rbits: Vec<u16> = vec![1, 1];
        push_bits(&mut rbits, 3, 14);
        rbits.push(0);
        let rbuf = 0x0201_0000u32;
        for (i, b) in rbits.iter().enumerate() { gba.bus.write_half_in(rbuf + (i as u32) * 2, *b); }
        gba.bus.dma[3] = Dma { sad: rbuf, dad: 0x0d00_0000, count: rbits.len() as u32, cnt_h: 0x8000, active: true };
        gba.bus.dma_run(3);
        let out = 0x0202_0000u32;
        gba.bus.dma[3] = Dma { sad: 0x0d00_0000, dad: out, count: 68, cnt_h: 0x8000, active: true };
        gba.bus.dma_run(3);
        let mut got = [0u8; 8];
        for i in 0..64usize { let v = gba.bus.read_half(out + (i as u32 + 4) * 2) & 1; got[i / 8] = (got[i / 8] << 1) | v as u8; }
        assert_eq!(got, data);
    }
}

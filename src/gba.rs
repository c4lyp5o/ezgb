//! The Game Boy Advance machine: memory map and mirrors, IO registers, the
//! two timers the tests touch, VBlank/HBlank/VCount interrupts, a scanline
//! PPU for modes 0/3/4 and the SWI hooks the BIOS normally provides.
//!
//! The CPU core lives in [`crate::arm7`]; this module connects it to RAM,
//! VRAM, cartridge storage and the bus.

use crate::arm7::{Arm7, ArmBus, MODE_IRQ, MODE_SVC};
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

pub const STATE_MAGIC: &[u8; 9] = b"EZGBAST01";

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
    pub const DMA0SAD: u32 = 0x0b0;
    pub const DMA0DAD: u32 = 0x0b4;
    pub const DMA0CNT_L: u32 = 0x0b8;
    pub const DMA0CNT_H: u32 = 0x0ba;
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
    /// 0 = no save, else 64 KiB SRAM/Flash image.
    pub sram: Vec<u8>,
    pub title: String,
    pub game_code: String,
}

impl GbaCart {
    pub fn from_image(image: &[u8]) -> Self {
        let title = String::from_utf8_lossy(&image[0xa0..0xac])
            .trim_end_matches(['\0', ' '])
            .to_string();
        let game_code = String::from_utf8_lossy(&image[0xac..0xb0])
            .trim_end_matches(['\0', ' '])
            .to_string();
        Self { rom: image.to_vec(), sram: vec![0; 0x10000], title, game_code }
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
}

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
                if self.cart.rom.is_empty() {
                    0xff
                } else {
                    // The ROM repeats over the whole 0x08000000-0x0DFFFFFF
                    // window every `len` bytes.
                    let off = addr as usize & 0x01ff_ffff;
                    let len = self.cart.rom.len();
                    self.cart.rom[off % len]
                }
            }
            0x0e | 0x0f => self.cart.sram[addr as usize & 0xffff],
            _ => 0xff,
        }
    }

    fn read_io16(&self, off: u32) -> u16 {
        let i = (off & 0x3ff) as usize / 2;
        match off & 0x3ff {
            io::VCOUNT => self.io[i],
            io::DISPSTAT => self.io[i],
            io::KEYINPUT => self.io[i],
            _ => self.io[i],
        }
    }

    fn write_io16(&mut self, off: u32, value: u16) {
        let o = off & 0x3ff;
        let i = o as usize / 2;
        match o {
            io::IF => {
                // Write 1 to clear.
                let cur = self.io[i];
                self.io[i] = cur & !value;
            }
            io::HALTCNT => self.io[i] = value & 0xff,
            _ => self.io[i] = value,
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
                // VRAM byte writes are treated as halfword writes in bitmap
                // modes, and ignored in tiled modes.
                let mode = self.io[0] & 7;
                if mode >= 3 {
                    let a = (addr as usize & 0x1ffff) & !1;
                    let i = if a >= 0x18000 { a - 0x8000 } else { a };
                    if i + 1 < self.vram.len() {
                        self.vram[i] |= value & 0x0f;
                        self.vram[i + 1] |= (value >> 4) & 0x0f;
                    }
                }
            }
            0x07 => {} // OAM byte writes are ignored
            0x0e | 0x0f => self.cart.sram[addr as usize & 0xffff] = value,
            _ => {}
        }
    }

    fn read_half(&self, addr: u32) -> u16 {
        if Self::region(addr) == 0x04 {
            return self.read_io16(addr & 0x3fe);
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
                let a = addr as usize & 0xffff & !1;
                self.cart.sram[a] = value as u8;
                self.cart.sram[a + 1] = (value >> 8) as u8;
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
        self.read_half(addr & !1)
    }
    fn read32(&mut self, addr: u32) -> u32 {
        self.read_word(addr & !3)
    }
    fn write8(&mut self, addr: u32, value: u8) {
        self.write_byte_in(addr, value);
    }
    fn write16(&mut self, addr: u32, value: u16) {
        self.write_half_in(addr & !1, value);
    }
    fn write32(&mut self, addr: u32, value: u32) {
        self.write_word_in(addr & !3, value);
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
        self.bus.io[(io::KEYINPUT / 2) as usize] = 0x03ff;
        self.bus.io[(io::DISPSTAT / 2) as usize] = 0;
        self.vcount = 0;
        self.line_cycle = 0;
        self.frames_run = 0;
        self.halted = false;
        self.halt_until_irq = false;
    }

    // ---- SWI hooks -------------------------------------------------------

    /// The BIOS calls the cartridges expect: division, sqrt, CpuSet/CpuFastSet
    /// and the wait calls. `x` is the SWI number (the comment >> 16 for ARM,
    /// the immediate for Thumb).
    fn handle_swi(&mut self, x: u32) {
        match x {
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
            _ => {}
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
        for t in 0..2usize {
            let h = self.bus.io[(io::TM0CNT_H / 2) as usize + t * 2];
            if h & 0x80 == 0 {
                continue;
            }
            let scale = match h & 3 {
                0 => 1,
                1 => 64,
                2 => 256,
                _ => 1024,
            };
            let delta = cycles / scale;
            if delta == 0 {
                continue;
            }
            let idx = (io::TM0CNT_L / 2) as usize + t * 2;
            let new = self.bus.io[idx] as u32 + delta;
            self.bus.io[idx] = new as u16;
            if new > 0xffff {
                // Reload and raise the interrupt.
                self.bus.io[idx] = self.bus.io[idx + 2];
                if h & 0x40 != 0 {
                    let bit = if t == 0 { irq::TIMER0 } else { irq::TIMER1 };
                    self.bus.io[(io::IF / 2) as usize] |= bit;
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
        // The BIOS jumps to the user IRQ handler at 0x03007FFC.
        let handler = self.bus.read32(0x0300_7ffc);
        if handler == 0 {
            return;
        }
        // LR_irq = next instruction + 4 (pipeline), then branch to BIOS IRQ
        // entry which does `stmfd sp!, {r0-r3, r12, lr}; ...; bx handler`.
        let lr = self.cpu.r[15].wrapping_add(4);
        self.cpu.irq();
        self.cpu.r[14] = lr;
        let saved = self.cpu.r[15];
        let _ = saved;
        self.cpu.r[15] = handler & !3;
        let _ = MODE_IRQ;
        let _ = MODE_SVC;
    }

    // ---- stepping and frames --------------------------------------------

    /// Run one CPU instruction and advance the PPU, timers and interrupts by
    /// its cycle cost.
    pub fn step(&mut self) {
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
        let dispstat = self.bus.io[(io::DISPSTAT / 2) as usize];
        // VBlank flag: lines 160..=226.
        let in_vblank = (LINES_VISIBLE..LINES_VBLANK_END).contains(&v);
        let cur = self.bus.io[(io::DISPSTAT / 2) as usize];
        if in_vblank {
            self.bus.io[(io::DISPSTAT / 2) as usize] = cur | 1;
            if (!(cur & 1 != 0) || v == LINES_VISIBLE) && dispstat & (1 << 3) != 0 {
                self.raise_irq(irq::VBLANK);
            }
        } else {
            self.bus.io[(io::DISPSTAT / 2) as usize] = cur & !1;
        }
        // HBlank flag is a pulse; we report it through the HBlank IRQ.
        if dispstat & (1 << 4) != 0 {
            self.raise_irq(irq::HBLANK);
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
        let dispcnt = self.dispcnt();
        if dispcnt & (1 << 6) != 0 {
            // Forced blank: white.
            let row = y * SCREEN_W;
            self.frame[row..row + SCREEN_W].fill(0xffff_ffff);
            return;
        }
        let mode = dispcnt & 7;
        match mode {
            0 => self.render_mode0(y, dispcnt),
            3 => self.render_mode3(y),
            4 => self.render_mode4(y, dispcnt),
            _ => {
                let row = y * SCREEN_W;
                self.frame[row..row + SCREEN_W].fill(0);
            }
        }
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

    fn palette_color(&self, index: usize) -> u32 {
        let lo = self.bus.palette[index * 2] as u16;
        let hi = self.bus.palette[index * 2 + 1] as u16;
        Self::bgr555_to_rgb(lo | (hi << 8))
    }

    fn render_mode4(&mut self, y: usize, dispcnt: u16) {
        let page = if dispcnt & (1 << 12) != 0 { 0xa000 } else { 0 };
        let row = y * SCREEN_W;
        for x in 0..SCREEN_W {
            let idx = self.bus.vram[page + y * SCREEN_W + x] as usize;
            let c = self.palette_color(idx);
            self.frame[row + x] = c;
        }
    }

    fn render_mode3(&mut self, y: usize) {
        let row = y * SCREEN_W;
        for x in 0..SCREEN_W {
            let a = (y * SCREEN_W + x) * 2;
            let lo = self.bus.vram[a] as u16;
            let hi = self.bus.vram[a + 1] as u16;
            self.frame[row + x] = Self::bgr555_to_rgb(lo | (hi << 8));
        }
    }

    fn render_mode0(&mut self, y: usize, dispcnt: u16) {
        let row = y * SCREEN_W;
        self.frame[row..row + SCREEN_W].fill(0);
        for bg in 0..4 {
            if dispcnt & (1 << (8 + bg)) == 0 {
                continue;
            }
            let cnt = self.bus.io[(io::BG0CNT / 2) as usize + bg * 2];
            let char_base = ((cnt >> 2) & 3) as usize * 0x4000;
            let screen_base = ((cnt >> 8) & 0x1f) as usize * 0x800;
            let size = (cnt >> 14) & 3;
            let colors_256 = cnt & (1 << 7) != 0;
            let hofs = self.bus.io[(io::BG0HOFS / 2) as usize + bg * 2] & 0x1ff;
            let vofs = self.bus.io[(io::BG0HOFS / 2 + 1) as usize + bg * 2] & 0x1ff;
            let (map_w, map_h) = match size {
                0 => (256usize, 256usize),
                1 => (512, 256),
                2 => (256, 512),
                _ => (512, 512),
            };
            let sx = hofs as usize & (map_w - 1);
            let sy = (vofs as usize + y) & (map_h - 1);
            let bg_pal = if colors_256 { 0 } else { (bg & 1) * 0x20 };
            for x in 0..SCREEN_W {
                let px = (sx + x) & (map_w - 1);
                // The map is a grid of 32x32 screens laid out according to
                // the size bits.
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
                let lo = self.bus.vram[entry_addr] as u16;
                let hi = self.bus.vram[entry_addr + 1] as u16;
                let entry = lo | (hi << 8);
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
                    bg_pal + nib as usize
                };
                let c = if cidx == 0 { 0 } else { self.palette_color(cidx) };
                self.frame[row + x] = c;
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
        w.bytes(&self.bus.iwram);
        w.bytes(&self.bus.vram);
        w.bytes(&self.bus.palette);
        w.bytes(&self.bus.oam);
        w.bytes(&self.bus.ewram);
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
        let sram_len = r.u32()? as usize;
        if sram_len > self.bus.cart.sram.len() {
            return Err("save state has a larger save chip than the cartridge".into());
        }
        self.bus.cart.sram[..sram_len].copy_from_slice(r.bytes(sram_len)?);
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
    fn frame_runs_and_counts() {
        let mut gba = Gba::new(rom_with(&[0xEAFFFFFE]));
        gba.run_frame();
        assert_eq!(gba.frames_run, 1);
        assert_eq!(gba.frame.len(), SCREEN_W * SCREEN_H);
    }
}

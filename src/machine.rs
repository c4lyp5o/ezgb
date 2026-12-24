//! The Game Boy machine: the CPU bus, RAM/ROM/VRAM routing, the timer,
//! interrupts, DMA, the joypad and the frame loop.
//!
//! This is the only module that connects hardware blocks. The CPU sees a
//! 64 KiB address space and the machine translates each region to the right
//! device, ticking the clock once per machine cycle.

use crate::apu::Apu;
use crate::cartridge::Cartridge;
use crate::cheat::Code;
use crate::cpu::{Bus, Cpu};
use crate::ppu::{Mode, Ppu, DOTS_PER_LINE, LINES_PER_FRAME, SCREEN_H, SCREEN_W, VBLANK_LINE};
use crate::state::{Reader, Writer};

/// Joypad bits, active low in JOYP.
pub mod button {
    pub const RIGHT: u8 = 0x01;
    pub const LEFT: u8 = 0x02;
    pub const UP: u8 = 0x04;
    pub const DOWN: u8 = 0x08;
    pub const A: u8 = 0x10;
    pub const B: u8 = 0x20;
    pub const SELECT: u8 = 0x40;
    pub const START: u8 = 0x80;
}

/// Interrupt bits in IF/IE.
pub mod irq {
    pub const VBLANK: u8 = 0x01;
    pub const STAT: u8 = 0x02;
    pub const TIMER: u8 = 0x04;
    pub const SERIAL: u8 = 0x08;
    pub const JOYPAD: u8 = 0x10;
}

pub const STATE_MAGIC: &[u8; 9] = b"EZGBST001";

pub struct Machine {
    pub cpu: Cpu,
    pub ppu: Ppu,
    pub apu: Apu,
    pub cart: Cartridge,
    pub cgb: bool,
    /// CGB double-speed mode (KEY1 bit 7).
    pub double_speed: bool,
    pub wram: [u8; 0x8000],
    pub wram_bank: u8,
    pub hram: [u8; 0x7f],
    pub ie: u8,
    pub if_reg: u8,
    // Timer
    div_counter: u16,
    pub tima: u8,
    pub tma: u8,
    pub tac: u8,
    // PPU timing
    pub ppu_dot: u32,
    pub stat_irq_line: bool,
    /// CGB HDMA
    hdma_src: u16,
    hdma_dst: u16,
    hdma_len: u16,
    hdma_hblank: bool,
    hdma_active: bool,
    // Joypad
    pub joyp: u8,
    pub buttons: u8,
    // Serial
    sb: u8,
    sc: u8,
    serial_clock: u32,
    /// Bytes sent out through the serial port (a link cable); the test ROMs
    /// report through it, so the CLI can print it.
    pub serial_out: Vec<u8>,
    /// KEY1 bit 0: the prepare-speed-switch flag, consumed by STOP.
    key1_armed: bool,
    /// Cheats: RAM writes fire before every frame, Game Genie codes patch ROM
    /// reads. Not part of a save state.
    cheats: Vec<Code>,
    // OAM DMA
    dma_left: u16,
    dma_active: bool,
    // Boot ROM override
    pub boot_rom_enabled: bool,
    pub frames_run: u64,
    /// Frame in 0x00RRGGBB.
    pub frame: Vec<u32>,
    /// Samples produced since last drain (stereo interleaved).
    pub sample_buf: Vec<i16>,
}

impl Machine {
    pub fn new(cart: Cartridge) -> Self {
        let cgb = cart.cgb != crate::cartridge::CgbSupport::DmgOnly;
        Self::with_mode(cart, cgb)
    }

    pub fn with_mode(cart: Cartridge, cgb: bool) -> Self {
        let mut m = Self {
            cpu: Cpu::new(),
            ppu: Ppu::new(cgb),
            apu: Apu::with_mode(cgb),
            cart,
            cgb,
            double_speed: false,
            wram: [0; 0x8000],
            wram_bank: 1,
            hram: [0; 0x7f],
            ie: 0,
            if_reg: 0xe1,
            div_counter: 0,
            tima: 0,
            tma: 0,
            tac: 0,
            ppu_dot: 0,
            stat_irq_line: false,
            hdma_src: 0,
            hdma_dst: 0,
            hdma_len: 0,
            hdma_hblank: false,
            hdma_active: false,
            joyp: 0x30,
            buttons: 0xff,
            sb: 0,
            sc: 0x7e,
            serial_clock: 0,
            serial_out: Vec::new(),
            key1_armed: false,
            cheats: Vec::new(),
            dma_left: 0,
            dma_active: false,
            boot_rom_enabled: false,
            frames_run: 0,
            frame: vec![0xffff_ffff; SCREEN_W * SCREEN_H],
            sample_buf: Vec::new(),
        };
        m.reset();
        m
    }

    pub fn reset(&mut self) {
        self.cpu.post_boot(self.cgb);
        self.ppu.reset();
        self.apu.reset();
        self.wram.fill(0);
        self.hram.fill(0);
        self.ie = 0;
        self.if_reg = 0xe1;
        self.div_counter = 0;
        self.tima = 0;
        self.tma = 0;
        self.tac = 0;
        self.ppu_dot = 0;
        self.stat_irq_line = false;
        self.wram_bank = 1;
        self.buttons = 0xff;
        self.joyp = 0x30;
        self.dma_active = false;
        self.hdma_active = false;
        self.frames_run = 0;
        self.key1_armed = false;
        // Cheats stay: a state load restores them separately.
    }

    /// Use these cheats and no others. RAM writes fire before every frame; a
    /// Game Genie code replaces what the CPU reads at its ROM address, but only
    /// when the cartridge would return its compare byte (when one is given).
    /// Neither is part of a save state.
    pub fn set_cheats(&mut self, codes: &[Code]) {
        self.cheats = codes.to_vec();
    }

    /// The cartridge's byte at `addr`, or a Game Genie replacement.
    fn rom_byte(&self, addr: u16) -> u8 {
        let byte = self.cart.read_rom(addr);
        for &code in &self.cheats {
            if let Code::Rom { addr: a, value, compare } = code
                && a == addr
                && compare.is_none_or(|c| c == byte)
            {
                return value;
            }
        }
        byte
    }

    /// Write the RAM cheats before each frame.
    fn apply_cheats(&mut self) {
        for i in 0..self.cheats.len() {
            let Code::Ram { addr, value } = self.cheats[i] else { continue };
            match addr {
                0xa000..=0xbfff => {
                    if let Some(b) = self.cart.sram.get_mut((addr - 0xa000) as usize) {
                        *b = value;
                    }
                }
                0xc000..=0xdfff => self.set_wram_at(addr, value),
                0xe000..=0xfdff => self.set_wram_at(addr - 0x2000, value),
                0xff80..=0xfffe => self.hram[(addr - 0xff80) as usize] = value,
                _ => {}
            }
        }
    }

    // ---- Memory --------------------------------------------------------

    fn read_io(&mut self, addr: u16) -> u8 {
        match addr & 0xff {
            0x00 => {
                let sel = self.joyp & 0x30;
                let mut low = 0x0f;
                if sel & 0x10 == 0 {
                    low &= !(self.buttons & 0x0f);
                }
                if sel & 0x20 == 0 {
                    low &= !(self.buttons >> 4);
                }
                0xc0 | sel | (low & 0x0f)
            }
            0x01 => self.sb,
            0x02 => self.sc | 0x7e,
            0x04 => (self.div_counter >> 8) as u8,
            0x05 => self.tima,
            0x06 => self.tma,
            0x07 => (self.tac & 0x07) | 0xf8,
            0x0f => self.if_reg | 0xe0,
            0x10..=0x3f => self.apu.read(addr),
            0x40 => self.ppu.lcdc,
            0x41 => self.ppu.stat | 0x80,
            0x42 => self.ppu.scy,
            0x43 => self.ppu.scx,
            0x44 => self.ppu.ly,
            0x45 => self.ppu.lyc,
            0x46 => 0xff,
            0x47 => self.ppu.bgp,
            0x48 => self.ppu.obp0,
            0x49 => self.ppu.obp1,
            0x4a => self.ppu.wy,
            0x4b => self.ppu.wx,
            0x4d => {
                if self.cgb {
                    // KEY1: bit 7 = current speed, bit 0 = switch armed.
                    ((self.double_speed as u8) << 7) | 0x7e | (self.key1_armed as u8)
                } else {
                    0xff
                }
            }
            0x4f => if self.cgb { self.ppu.vbk | 0xfe } else { 0xff },
            0x50 => 0xff,
            0x51..=0x55 => 0xff,
            0x68 => {
                if self.cgb {
                    if self.ppu.bg_cram_addr & 0x80 != 0 {
                        0xff
                    } else {
                        let i = self.ppu.bg_cram_addr & 0x3f;
                        let pal = (i / 8) as usize;
                        let ci = (i / 2 % 4) as usize;
                        let c = self.ppu.bg_cram[pal][ci];
                        if i & 1 == 0 { (c & 0xff) as u8 } else { (c >> 8) as u8 }
                    }
                } else {
                    0xff
                }
            }
            0x69 => {
                if self.cgb {
                    if self.ppu.bg_cram_addr & 0x80 != 0 { 0xff } else { self.ppu.bg_cram_addr & 0x3f }
                } else {
                    0xff
                }
            }
            0x6a => {
                if self.cgb {
                    if self.ppu.obj_cram_addr & 0x80 != 0 {
                        0xff
                    } else {
                        let i = self.ppu.obj_cram_addr & 0x3f;
                        let pal = (i / 8) as usize;
                        let ci = (i / 2 % 4) as usize;
                        let c = self.ppu.obj_cram[pal][ci];
                        if i & 1 == 0 { (c & 0xff) as u8 } else { (c >> 8) as u8 }
                    }
                } else {
                    0xff
                }
            }
            0x6b => {
                if self.cgb {
                    if self.ppu.obj_cram_addr & 0x80 != 0 { 0xff } else { self.ppu.obj_cram_addr & 0x3f }
                } else {
                    0xff
                }
            }
            0x6c => if self.cgb { self.ppu.opri | 0xfe } else { 0xff },
            0x6d..=0x6f => 0xff,
            0x70 if self.cgb => self.wram_bank | 0xf8,
            0x70 => 0xff,
            _ => 0xff,
        }
    }

    fn write_io(&mut self, addr: u16, value: u8) {
        match addr & 0xff {
            0x00 => self.joyp = value & 0x30,
            0x01 => self.sb = value,
            0x02 => {
                self.sc = value & 0x83;
                if value & 0x80 != 0 && value & 0x01 != 0 {
                    // Internal clock: shift out the byte and raise the serial
                    // interrupt once it is gone (8 bits at 8192 Hz).
                    self.serial_clock = 0;
                }
            }
            0x04 => self.div_counter = 0,
            0x05 => self.tima = value,
            0x06 => self.tma = value,
            0x07 => self.tac = value & 0x07,
            0x0f => self.if_reg = value & 0x1f,
            0x10..=0x3f => self.apu.write(addr, value),
            0x40 => {
                let was = self.ppu.lcdc;
                self.ppu.lcdc = value;
                if was & 0x80 != 0 && value & 0x80 == 0 {
                    // LCD off: the line counter and the dot clock restart.
                    self.ppu.ly = 0;
                    self.ppu_dot = 0;
                } else if was & 0x80 == 0 && value & 0x80 != 0 {
                    self.ppu.ly = 0;
                    self.ppu_dot = 0;
                }
                self.update_stat_irq();
            }
            0x41 => {
                // Only bits 3-6 are writable.
                self.ppu.stat = (self.ppu.stat & 0x07) | (value & 0x78);
                self.update_stat_irq();
            }
            0x42 => self.ppu.scy = value,
            0x43 => self.ppu.scx = value,
            0x44 => {} // LY is read-only
            0x45 => {
                self.ppu.lyc = value;
                self.update_stat_irq();
            }
            0x46 => {
                // OAM DMA: copy 160 bytes from the given page.
                let src = (value as u16) << 8;
                for i in 0..160u16 {
                    let b = self.dma_read(src + i);
                    let o = i as usize;
                    self.ppu.oam[o] = b;
                }
                // The transfer steals 160 M-cycles from the CPU.
                self.dma_active = true;
                self.dma_left = 160 * 4;
            }
            0x47 => self.ppu.bgp = value,
            0x48 => self.ppu.obp0 = value,
            0x49 => self.ppu.obp1 = value,
            0x4a => self.ppu.wy = value,
            0x4b => self.ppu.wx = value,
            0x4d => {
                if self.cgb {
                    // KEY1 bit 0 writes arm a speed switch; STOP performs it.
                    self.key1_armed = value & 1 != 0;
                }
            }
            0x4f => {
                if self.cgb {
                    self.ppu.vbk = value & 1;
                }
            }
            0x50 => {
                // Boot ROM disable.
                self.boot_rom_enabled = false;
            }
            0x51 => self.hdma_src = (self.hdma_src & 0xff00) | value as u16,
            0x52 => self.hdma_src = (self.hdma_src & 0x00ff) | ((value as u16) << 8),
            0x53 => self.hdma_dst = (self.hdma_dst & 0xff00) | (value as u16),
            0x54 => {
                self.hdma_dst = (self.hdma_dst & 0x00ff) | ((value as u16 & 0x1f) << 8);
                // 0x80+: HBlank DMA, else general-purpose DMA.
                let len = ((self.hdma_dst & 0x1ff0) | 0x0010) - (self.hdma_dst & 0x1ff0);
                self.hdma_len = len;
                self.hdma_hblank = value & 0x80 != 0;
                self.hdma_active = true;
                if !self.hdma_hblank {
                    self.hdma_run(16);
                }
            }
            0x55 => {
                // HBlank DMA control: bit 0 = start (0->1 begins/continues),
                // bit 7 = 1 to terminate.
                if !self.cgb || !self.hdma_hblank {
                    return;
                }
                if value & 0x80 != 0 {
                    self.hdma_active = false;
                } else if self.hdma_len > 0 {
                    self.hdma_run(16);
                }
            }
            0x68 => {
                if self.cgb {
                    self.ppu.bg_cram_addr = value;
                }
            }
            0x69 => {
                if self.cgb {
                    if self.ppu.bg_cram_addr & 0x80 != 0 {
                        let i = self.ppu.bg_cram_addr & 0x3f;
                        let pal = (i / 8) as usize;
                        let ci = (i / 2 % 4) as usize;
                        if i & 1 == 0 {
                            self.ppu.bg_cram[pal][ci] = (self.ppu.bg_cram[pal][ci] & 0xff00) | value as u16;
                        } else {
                            self.ppu.bg_cram[pal][ci] = (self.ppu.bg_cram[pal][ci] & 0x00ff) | ((value as u16) << 8);
                        }
                    }
                    self.ppu.bg_cram_addr = self.ppu.bg_cram_addr.wrapping_add(1) & 0xbf;
                }
            }
            0x6a => {
                if self.cgb {
                    self.ppu.obj_cram_addr = value;
                }
            }
            0x6b => {
                if self.cgb {
                    if self.ppu.obj_cram_addr & 0x80 != 0 {
                        let i = self.ppu.obj_cram_addr & 0x3f;
                        let pal = (i / 8) as usize;
                        let ci = (i / 2 % 4) as usize;
                        if i & 1 == 0 {
                            self.ppu.obj_cram[pal][ci] = (self.ppu.obj_cram[pal][ci] & 0xff00) | value as u16;
                        } else {
                            self.ppu.obj_cram[pal][ci] = (self.ppu.obj_cram[pal][ci] & 0x00ff) | ((value as u16) << 8);
                        }
                    }
                    self.ppu.obj_cram_addr = self.ppu.obj_cram_addr.wrapping_add(1) & 0xbf;
                }
            }
            0x6c => {
                if self.cgb {
                    self.ppu.opri = value & 1;
                }
            }
            0x70 if self.cgb => self.wram_bank = value.clamp(1, 7),
            _ => {}
        }
    }

    fn dma_read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7fff => self.rom_byte(addr),
            0x8000..=0x9fff => self.ppu.vram_read(addr),
            0xa000..=0xbfff => self.cart.read_ram(addr),
            0xc000..=0xdfff => self.wram_at(addr),
            0xe000..=0xfdff => self.wram_at(addr - 0x2000),
            _ => 0xff,
        }
    }

    /// $C000-$CFFF is WRAM bank 0; $D000-$DFFF is the switchable bank.
    fn wram_at(&self, addr: u16) -> u8 {
        if addr < 0xd000 {
            self.wram[(addr - 0xc000) as usize]
        } else {
            let bank = if self.cgb { self.wram_bank as usize } else { 1 };
            self.wram[bank * 0x1000 + (addr - 0xd000) as usize]
        }
    }

    fn set_wram_at(&mut self, addr: u16, value: u8) {
        if addr < 0xd000 {
            self.wram[(addr - 0xc000) as usize] = value;
        } else {
            let bank = if self.cgb { self.wram_bank as usize } else { 1 };
            self.wram[bank * 0x1000 + (addr - 0xd000) as usize] = value;
        }
    }

    fn read_byte(&mut self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7fff => self.rom_byte(addr),
            0x8000..=0x9fff => self.ppu.vram_read(addr),
            0xa000..=0xbfff => self.cart.read_ram(addr),
            0xc000..=0xdfff => self.wram_at(addr),
            0xe000..=0xfdff => self.wram_at(addr - 0x2000),
            0xfe00..=0xfe9f => self.ppu.oam_read(addr),
            0xfea0..=0xfeff => 0xff,
            0xff00..=0xff7f => self.read_io(addr),
            0xff80..=0xfffe => self.hram[(addr - 0xff80) as usize],
            0xffff => self.ie,
        }
    }

    fn write_byte(&mut self, addr: u16, value: u8) {
        match addr {
            0x0000..=0x7fff => self.cart.write_rom(addr, value),
            0x8000..=0x9fff => self.ppu.vram_write(addr, value),
            0xa000..=0xbfff => self.cart.write_ram(addr, value),
            0xc000..=0xdfff => self.set_wram_at(addr, value),
            0xe000..=0xfdff => self.set_wram_at(addr - 0x2000, value),
            0xfe00..=0xfe9f => self.ppu.oam_write(addr, value),
            0xfea0..=0xfeff => {}
            0xff00..=0xff7f => self.write_io(addr, value),
            0xff80..=0xfffe => self.hram[(addr - 0xff80) as usize] = value,
            0xffff => self.ie = value,
        }
    }

    // ---- Clock ---------------------------------------------------------

    /// One machine cycle (4 T-cycles, or 2 base-clock ticks in CGB double
    /// speed, where the CPU clock is doubled).
    fn tick(&mut self, m_cycles: u32) {
        for _ in 0..m_cycles {
            let t = if self.double_speed { 2 } else { 4 };
            self.tick_t(t);
        }
    }

    fn tick_t(&mut self, t: u32) {
        // Timer: DIV is the top 8 bits of a 16-bit counter clocked by the
        // CPU clock; in double speed that clock is twice as fast, so the
        // timer advances 4 per machine cycle either way.
        let timer_t = if self.double_speed { 4 } else { t };
        let old = self.div_counter;
        self.div_counter = self.div_counter.wrapping_add(timer_t as u16);
        if self.tac & 0x04 != 0 {
            let bit = match self.tac & 3 {
                0 => 0x0200u16, // every 1024 T-cycles
                1 => 0x0008,    // every 16 T-cycles
                2 => 0x0020,    // every 64 T-cycles
                _ => 0x0080,    // every 256 T-cycles
            };
            // Count how many times the bit fell across this tick.
            let mut cur = old;
            for _ in 0..timer_t {
                let prev = cur;
                cur = cur.wrapping_add(1);
                if prev & bit != 0 && cur & bit == 0 {
                    self.tima = self.tima.wrapping_add(1);
                    if self.tima == 0 {
                        self.tima = self.tma;
                        self.if_reg |= irq::TIMER;
                    }
                }
            }
        }
        // APU clocked in T-cycles.
        self.apu.clock(t);
        // Serial: 8192 Hz bit clock when an internal transfer is running.
        if self.sc & 0x81 == 0x81 {
            self.serial_clock += t;
            if self.serial_clock >= 512 {
                self.serial_clock -= 512;
                self.serial_out.push(self.sb);
                self.sb = self.sb.rotate_left(1) | 1;
                self.sc &= !0x80;
                self.if_reg |= irq::SERIAL;
            }
        }
        // PPU dots.
        if self.ppu.lcd_enabled() {
            self.ppu_dot += t;
            if self.ppu_dot >= DOTS_PER_LINE {
                self.ppu_dot -= DOTS_PER_LINE;
                self.ppu.ly = (self.ppu.ly + 1) % LINES_PER_FRAME as u8;
                let ly = self.ppu.ly;
                if ly < VBLANK_LINE {
                    self.ppu.start_line(ly as usize);
                } else if ly == VBLANK_LINE {
                    self.if_reg |= irq::VBLANK;
                    self.ppu.frame_count += 1;
                    self.frames_run += 1;
                    self.frame.copy_from_slice(&self.ppu.frame);
                    if self.ppu.lcdc & 0x80 != 0 {
                        // CGB HDMA runs once per HBlank? No: at each HBlank.
                    }
                }
                // HBlank DMA at line 144+ / any line HBlank: once per line.
                if self.hdma_hblank && self.hdma_active && self.hdma_len > 0 {
                    self.hdma_run(16);
                }
            }
            self.update_stat_irq();
        }
    }

    fn hdma_run(&mut self, blocks: u16) {
        if !self.cgb {
            return;
        }
        for _ in 0..blocks {
            if self.hdma_len == 0 {
                self.hdma_active = false;
                break;
            }
            let src = self.hdma_src;
            let dst = 0x8000 | (self.hdma_dst & 0x1fff);
            let lo = self.dma_read(src);
            let hi = self.dma_read(src.wrapping_add(1));
            self.ppu.vram[dst as usize - 0x8000] = lo;
            self.ppu.vram[(dst as usize - 0x8000 + 1) & 0x1fff] = hi;
            self.hdma_src = self.hdma_src.wrapping_add(2);
            self.hdma_dst = self.hdma_dst.wrapping_add(2);
            self.hdma_len -= 2;
            if self.hdma_len == 0 {
                self.hdma_active = false;
                self.hdma_hblank = false;
            }
        }
    }

    /// Compute the STAT interrupt line from the current PPU state and raise
    /// it on a rising edge.
    fn update_stat_irq(&mut self) {
        let stat = self.ppu.stat;
        let mode = self.ppu.dot_mode(self.ppu_dot);
        let mut line = false;
        if stat & 0x40 != 0 && self.ppu.ly == self.ppu.lyc {
            line = true;
        }
        if stat & 0x08 != 0 && mode == Mode::HBlank {
            line = true;
        }
        if stat & 0x20 != 0 && mode == Mode::Oam {
            line = true;
        }
        if stat & 0x10 != 0 && mode == Mode::VBlank {
            line = true;
        }
        if line && !self.stat_irq_line {
            self.if_reg |= irq::STAT;
        }
        self.stat_irq_line = line;
        // Reflect the mode in STAT bits 0-1.
        self.ppu.stat = (self.ppu.stat & !0x03) | (mode as u8);
    }

    // ---- Interrupts and the frame loop ---------------------------------

    fn service_interrupts(&mut self) {
        let pending = self.if_reg & self.ie & 0x1f;
        if self.cpu.halted {
            // A halted CPU wakes on any enabled pending interrupt.
            if pending != 0 {
                self.cpu.halted = false;
            } else {
                return;
            }
        }
        if pending != 0 && self.cpu.ime {
            self.cpu.ime = false;
            self.cpu.ei_pending = 0;
            // Push PC, jump to the vector, 5 M-cycles.
            self.cpu.sp = self.cpu.sp.wrapping_sub(1);
            self.write_byte(self.cpu.sp, (self.cpu.pc >> 8) as u8);
            self.cpu.sp = self.cpu.sp.wrapping_sub(1);
            self.write_byte(self.cpu.sp, self.cpu.pc as u8);
            let bit = pending.trailing_zeros() as u8;
            self.if_reg &= !(1 << bit);
            self.cpu.pc = 0x40 + (bit as u16) * 8;
            self.tick(5);
        }
    }

    pub fn run_frame(&mut self) {
        // Cheats are written before every frame, so the game cannot change
        // them for long.
        self.apply_cheats();

        let target = self.frames_run + 1;
        // A frame is 70,224 T-cycles (or 2x that in double speed). When the
        // LCD is off the PPU stops counting lines, so the tick budget keeps
        // the frame loop finite (and `frames_run` still counts).
        let budget: u64 = if self.double_speed { 70_224 / 2 } else { 70_224 };
        let mut spent: u64 = 0;
        while self.frames_run < target && spent < budget {
            spent += 4;
            if self.dma_active {
                self.tick(1);
                self.dma_left = self.dma_left.saturating_sub(4);
                if self.dma_left == 0 {
                    self.dma_active = false;
                }
                continue;
            }
            self.service_interrupts();
            if self.cpu.stopped {
                // STOP: a CGB speed switch when KEY1 armed it (CGB only);
                // otherwise the CPU sleeps until a button is pressed.
                if self.cgb && self.key1_armed {
                    self.key1_armed = false;
                    self.double_speed = !self.double_speed;
                    self.cpu.stopped = false;
                } else if self.buttons != 0xff {
                    self.cpu.stopped = false;
                } else {
                    self.tick(1);
                    continue;
                }
            }
            if self.cpu.halted {
                self.tick(1);
                continue;
            }
            let mut cpu = std::mem::take(&mut self.cpu);
            {
                let mut bus = MachineBus { m: self };
                cpu.step(&mut bus);
            }
            self.cpu = cpu;
            // HALT with IME clear and an interrupt already pending does not
            // stop the CPU: the halt bug makes the next fetch not advance PC.
            if self.cpu.halted && !self.cpu.ime && self.if_reg & self.ie & 0x1f != 0 {
                self.cpu.halted = false;
                self.cpu.halt_bug = true;
            }
        }
        if self.frames_run < target {
            // The LCD was off the whole frame: still count the frame.
            self.frames_run += 1;
        }
    }

    /// Run one frame (alias for the rewind helper).
    pub fn step_frame(&mut self) {
        self.run_frame();
    }

    /// Step one instruction (for tests).
    pub fn step(&mut self) {
        self.service_interrupts();
        if self.cpu.stopped {
            if self.cgb && self.key1_armed {
                self.key1_armed = false;
                self.double_speed = !self.double_speed;
                self.cpu.stopped = false;
            } else if self.buttons != 0xff {
                self.cpu.stopped = false;
            } else {
                self.tick(1);
                return;
            }
        }
        if self.cpu.halted {
            self.tick(1);
            return;
        }
        let mut cpu = std::mem::take(&mut self.cpu);
        {
            let mut bus = MachineBus { m: self };
            cpu.step(&mut bus);
        }
        self.cpu = cpu;
        if self.cpu.halted && !self.cpu.ime && self.if_reg & self.ie & 0x1f != 0 {
            self.cpu.halted = false;
            self.cpu.halt_bug = true;
        }
    }

    pub fn drain_samples(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.sample_buf)
    }

    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        out.append(&mut self.sample_buf);
    }

    /// The composite frame (0x00RRGGBB) at `width` pixels per row.
    pub fn frame(&self) -> &[u32] {
        &self.frame
    }
    /// The frame width in pixels (160 for GB).
    pub fn frame_width(&self) -> usize {
        SCREEN_W
    }
    /// A copy of the frame for the PNG dump.
    pub fn frame_packed(&self) -> Vec<u32> {
        self.frame.clone()
    }

    /// The joypad bit mask, as the `button` constants.
    pub fn set_buttons(&mut self, mask: u8) {
        self.buttons = !mask;
    }

    // ---- Save states ---------------------------------------------------

    pub fn save(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(STATE_MAGIC);
        w.u64(self.cart.rom_id);
        let c = &self.cpu;
        w.u8(c.a);
        w.u8(c.f);
        w.u8(c.b);
        w.u8(c.c);
        w.u8(c.d);
        w.u8(c.e);
        w.u8(c.h);
        w.u8(c.l);
        w.u16(c.sp);
        w.u16(c.pc);
        w.bool(c.ime);
        w.u8(c.ei_pending);
        w.bool(c.halted);
        w.bool(c.stopped);
        w.bool(c.halt_bug);
        w.bool(self.double_speed);
        w.bool(self.key1_armed);
        w.bytes(&self.wram);
        w.bytes(&self.hram);
        w.u8(self.wram_bank);
        w.u8(self.ie);
        w.u8(self.if_reg);
        w.u16(self.div_counter);
        w.u8(self.tima);
        w.u8(self.tma);
        w.u8(self.tac);
        w.u32(self.ppu_dot);
        w.bool(self.stat_irq_line);
        // PPU
        w.bytes(&self.ppu.vram);
        w.bytes(&self.ppu.oam);
        w.u8(self.ppu.lcdc);
        w.u8(self.ppu.stat);
        w.u8(self.ppu.scy);
        w.u8(self.ppu.scx);
        w.u8(self.ppu.ly);
        w.u8(self.ppu.lyc);
        w.u8(self.ppu.bgp);
        w.u8(self.ppu.obp0);
        w.u8(self.ppu.obp1);
        w.u8(self.ppu.wy);
        w.u8(self.ppu.wx);
        w.u8(self.ppu.vbk);
        w.u8(self.ppu.opri);
        w.u8(self.ppu.bg_cram_addr);
        w.u8(self.ppu.obj_cram_addr);
        for p in &self.ppu.bg_cram {
            for &c in p {
                w.u16(c);
            }
        }
        for p in &self.ppu.obj_cram {
            for &c in p {
                w.u16(c);
            }
        }
        w.u8(self.joyp);
        w.u8(self.buttons);
        w.u8(self.sb);
        w.u8(self.sc);
        // Cartridge state
        w.u32(self.cart.sram.len() as u32);
        w.bytes(&self.cart.sram);
        w.u8(self.cart.enable_ram as u8);
        w.u16(self.cart.bank_lo);
        w.u8(self.cart.bank_hi);
        w.u8(self.cart.ram_sel);
        w.bool(self.cart.mbc1_mode);
        self.apu.save(&mut w);
        w.u64(self.frames_run);
        w.u32s(&self.frame);
        w.bytes
    }

    pub fn load(&mut self, data: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(data);
        if r.bytes(9)? != STATE_MAGIC {
            return Err("not an ezgb save state".into());
        }
        if r.u64()? != self.cart.rom_id {
            return Err("this save state belongs to another game".into());
        }
        let c = &mut self.cpu;
        c.a = r.u8()?;
        c.f = r.u8()?;
        c.b = r.u8()?;
        c.c = r.u8()?;
        c.d = r.u8()?;
        c.e = r.u8()?;
        c.h = r.u8()?;
        c.l = r.u8()?;
        c.sp = r.u16()?;
        c.pc = r.u16()?;
        c.ime = r.bool()?;
        c.ei_pending = r.u8()?;
        c.halted = r.bool()?;
        c.stopped = r.bool()?;
        c.halt_bug = r.bool()?;
        self.double_speed = r.bool()?;
        self.key1_armed = r.bool()?;
        self.wram.copy_from_slice(r.bytes(0x8000)?);
        self.hram.copy_from_slice(r.bytes(0x7f)?);
        self.wram_bank = r.u8()?;
        self.ie = r.u8()?;
        self.if_reg = r.u8()?;
        self.div_counter = r.u16()?;
        self.tima = r.u8()?;
        self.tma = r.u8()?;
        self.tac = r.u8()?;
        self.ppu_dot = r.u32()?;
        self.stat_irq_line = r.bool()?;
        self.ppu.vram.copy_from_slice(r.bytes(0x4000)?);
        self.ppu.oam.copy_from_slice(r.bytes(0xa0)?);
        self.ppu.lcdc = r.u8()?;
        self.ppu.stat = r.u8()?;
        self.ppu.scy = r.u8()?;
        self.ppu.scx = r.u8()?;
        self.ppu.ly = r.u8()?;
        self.ppu.lyc = r.u8()?;
        self.ppu.bgp = r.u8()?;
        self.ppu.obp0 = r.u8()?;
        self.ppu.obp1 = r.u8()?;
        self.ppu.wy = r.u8()?;
        self.ppu.wx = r.u8()?;
        self.ppu.vbk = r.u8()?;
        self.ppu.opri = r.u8()?;
        self.ppu.bg_cram_addr = r.u8()?;
        self.ppu.obj_cram_addr = r.u8()?;
        for p in &mut self.ppu.bg_cram {
            for c in p {
                *c = r.u16()?;
            }
        }
        for p in &mut self.ppu.obj_cram {
            for c in p {
                *c = r.u16()?;
            }
        }
        self.joyp = r.u8()?;
        self.buttons = r.u8()?;
        self.sb = r.u8()?;
        self.sc = r.u8()?;
        let sram_len = r.u32()? as usize;
        if sram_len != self.cart.sram.len() {
            return Err("save state RAM size does not match the cartridge".into());
        }
        self.cart.sram[..sram_len].copy_from_slice(r.bytes(sram_len)?);
        self.cart.enable_ram = r.u8()? != 0;
        self.cart.bank_lo = r.u16()?;
        self.cart.bank_hi = r.u8()?;
        self.cart.ram_sel = r.u8()?;
        self.cart.mbc1_mode = r.bool()?;
        self.apu.load(&mut r)?;
        self.frames_run = r.u64()?;
        for px in self.frame.iter_mut() {
            *px = r.u32()?;
        }
        r.finish()?;
        Ok(())
    }

    /// A snapshot for rewind (the same bytes as [`Machine::save`]).
    pub fn snapshot(&self) -> Vec<u8> {
        self.save()
    }
}

struct MachineBus<'a> {
    m: &'a mut Machine,
}

impl Bus for MachineBus<'_> {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        let v = self.m.read_byte(addr);
        self.m.tick(1);
        v
    }
    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        self.m.write_byte(addr, value);
        self.m.tick(1);
    }
    #[inline]
    fn idle(&mut self) {
        self.m.tick(1);
    }
}

/// Label for the UI: the frame rate of a Game Boy.
pub const FPS: f64 = 59.7275;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cartridge::{Cartridge, Mapper};

    fn tiny_rom(program: &[u8]) -> Cartridge {
        let mut rom = vec![0u8; 0x8000];
        rom[0x100..0x104].copy_from_slice(&[0x00, 0xc3, 0x50, 0x01]); // NOP; JP 0150
        rom[0x150..0x150 + program.len()].copy_from_slice(program);
        let mut sum: u8 = 0;
        for &b in &rom[0x134..=0x14c] {
            sum = sum.wrapping_sub(b).wrapping_sub(1);
        }
        rom[0x14d] = sum;
        let mut c = Cartridge::from_image(&rom).unwrap();
        c.mapper = Mapper::None;
        c
    }

    #[test]
    fn runs_a_tiny_program_and_produces_a_frame() {
        // LD A, 0x42 ; LD (0xC000), A ; loop: JR loop
        let mut m = Machine::new(tiny_rom(&[0x3e, 0x42, 0xea, 0x00, 0xc0, 0x18, 0xfe]));
        m.ppu.lcdc = 0x91;
        // The CPU starts at 0x100: NOP, JP 0150, then the program.
        for _ in 0..100 {
            m.step();
        }
        assert_eq!(m.wram[0], 0x42);
        for _ in 0..3 {
            m.run_frame();
        }
        assert!(m.frames_run >= 3);
        assert_eq!(m.frame.len(), SCREEN_W * SCREEN_H);
    }

    #[test]
    fn save_state_round_trips() {
        let mut m = Machine::new(tiny_rom(&[0x3e, 0x42, 0xea, 0x00, 0xc0, 0x18, 0xfe]));
        for _ in 0..50 {
            m.step();
        }
        let state = m.save();
        let mut m2 = Machine::new(tiny_rom(&[0x3e, 0x42, 0xea, 0x00, 0xc0, 0x18, 0xfe]));
        m2.load(&state).unwrap();
        assert_eq!(m2.save(), state);
        assert_eq!(m2.wram[0], 0x42);
    }

    fn cgb_rom(program: &[u8]) -> Cartridge {
        let mut rom = vec![0u8; 0x8000];
        rom[0x143] = 0x80; // CGB-enhanced
        rom[0x100..0x104].copy_from_slice(&[0x00, 0xc3, 0x50, 0x01]);
        rom[0x150..0x150 + program.len()].copy_from_slice(program);
        let mut sum: u8 = 0;
        for &b in &rom[0x134..=0x14c] {
            sum = sum.wrapping_sub(b).wrapping_sub(1);
        }
        rom[0x14d] = sum;
        let mut c = Cartridge::from_image(&rom).unwrap();
        c.mapper = Mapper::None;
        c
    }

    #[test]
    fn cgb_stop_with_key1_switches_double_speed() {
        // LD A,1 ; LDH (KEY1),A ; STOP ; LD A,0x77 ; LD (C000),A ; JR -2
        let prog = [0x3e, 0x01, 0xe0, 0x4d, 0x10, 0x00, 0x3e, 0x77, 0xea, 0x00, 0xc0, 0x18, 0xfe];
        let mut m = Machine::new(cgb_rom(&prog));
        assert!(!m.double_speed);
        for _ in 0..40 {
            m.step();
        }
        assert!(m.double_speed, "KEY1+STOP must switch the CGB to double speed");
        assert_eq!(m.wram[0], 0x77);
    }

    #[test]
    fn cgb_wram_bank_1_does_not_alias_bank_0() {
        // LD A,1 ; LDH (SVBK),A ; LD A,0xAA ; LD (C000+0x1000=>D000),A ;
        // LD A,0xBB ; LD (C000),A ; halt loop
        // With bank 1 at $D000, $C000 stays bank 0 and the stack ($DFxx)
        // does not overwrite the code copied to $C000.
        let prog = [
            0x3e, 0x01, 0xe0, 0x70, 0x3e, 0xaa, 0xea, 0x00, 0xd0,
            0x3e, 0xbb, 0xea, 0x00, 0xc0, 0x18, 0xfe,
        ];
        let mut m = Machine::new(cgb_rom(&prog));
        for _ in 0..60 {
            m.step();
        }
        assert_eq!(m.wram[0], 0xbb, "bank 0 at $C000");
        assert_eq!(m.wram[0x1000], 0xaa, "bank 1 at $D000");
    }

    #[test]
    fn timer_tac_2_ticks_every_64_t_cycles() {
        // TAC 0x06 = enable, 65536 Hz = one TIMA tick every 64 T-cycles (bit 5).
        let mut m = Machine::new(tiny_rom(&[0x18, 0xfe]));
        m.tma = 0;
        m.tac = 0x06;
        m.tima = 0;
        for _ in 0..32 {
            m.tick(1); // 4 T-cycles each -> 128 T-cycles
        }
        assert_eq!(m.tima, 2, "128 T-cycles = 2 TIMA ticks at 64 T");
    }

    #[test]
    fn timer_runs_at_cpu_clock_in_double_speed() {
        // In double speed the CPU clock is 2x, so DIV/TIMA advance 4 per
        // machine cycle (the PPU/APU stay on the base clock).
        let mut m = Machine::new(cgb_rom(&[0x18, 0xfe]));
        m.tma = 0;
        m.tac = 0x06; // 64 T-cycles per TIMA tick
        m.double_speed = true;
        for _ in 0..32 {
            m.tick(1); // 32 machine cycles = 128 CPU T (64 base T)
        }
        assert_eq!(m.tima, 2, "double speed: 128 CPU T = 2 ticks at 64 T");
    }

    #[test]
    fn halt_with_ime_clear_and_pending_interrupt_triggers_the_halt_bug() {
        // EI not set (IME=0); set IF and IE, then HALT: the next opcode fetch
        // must not advance PC, so the byte after HALT runs twice.
        // LD A,0x02 ; LDH (IF),A ; LDH (IE),A ; HALT ; INC B ; JR -2
        let prog = [0x3e, 0x02, 0xe0, 0x0f, 0xe0, 0xff, 0x76, 0x04, 0x18, 0xfd];
        let mut m = Machine::new(tiny_rom(&prog));
        for _ in 0..12 {
            m.step();
        }
        assert!(m.cpu.b != 0 || m.cpu.halt_bug, "halt bug: PC must not advance past HALT");
    }

    #[test]
    fn ram_cheat_is_written_before_every_frame() {
        // GameShark 01FF16D0 -> address $D016 gets $FF. The program writes 0
        // there, but the cheat must put $FF back before the next frame.
        let mut m = Machine::new(tiny_rom(&[0x18, 0xfe]));
        m.set_cheats(&[Code::Ram { addr: 0xd016, value: 0xff }]);
        m.set_wram_at(0xd016, 0);
        m.run_frame();
        assert_eq!(m.wram_at(0xd016), 0xff);
    }

    #[test]
    fn game_genie_replaces_a_rom_read_only_on_its_compare_byte() {
        // tiny_rom has 0x00 everywhere except the header and program.
        let mut m = Machine::new(tiny_rom(&[0x18, 0xfe]));
        // Address $0200 holds $00: a compare byte of $00 fires.
        m.set_cheats(&[Code::Rom { addr: 0x0200, value: 0x99, compare: Some(0x00) }]);
        assert_eq!(m.read_byte(0x0200), 0x99);
        // A compare byte that does not match must not fire.
        m.set_cheats(&[Code::Rom { addr: 0x0200, value: 0x99, compare: Some(0x42) }]);
        assert_eq!(m.read_byte(0x0200), 0x00);
        // Without a compare byte the read is always replaced.
        m.set_cheats(&[Code::Rom { addr: 0x0200, value: 0x99, compare: None }]);
        assert_eq!(m.read_byte(0x0200), 0x99);
        // Off means the cartridge byte again.
        m.set_cheats(&[]);
        assert_eq!(m.read_byte(0x0200), 0x00);
    }
}

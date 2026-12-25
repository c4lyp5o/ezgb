//! The Game Boy machine: the CPU bus, RAM/ROM/VRAM routing, the timer,
//! interrupts, DMA, the joypad and the frame loop.
//!
//! This is the only module that connects hardware blocks. The CPU sees a
//! 64 KiB address space and the machine translates each region to the right
//! device, letting time pass once per machine cycle.
//!
//! Time is cheap: a machine cycle only adds to `debt`. The timer, serial port
//! and picture chip catch up when the next thing one of them does is due
//! (`next`), or when the CPU touches a register that depends on them; the
//! sound chip when its registers are used, and at the end of a frame. A halted
//! CPU goes straight to the next event.

use crate::apu::{Apu, Model};
use crate::cartridge::Cartridge;
use crate::cheat::Code;
use crate::cpu::{Bus, Cpu};
use crate::ppu::{Mode, Ppu, DOTS_PER_LINE, HBLANK_DOT, LINES_PER_FRAME, TRANSFER_DOT, VBLANK_LINE};
use crate::state::{Reader, Writer};

/// Joypad bits for [`Machine::set_buttons`]: 1 is held.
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

pub const STATE_MAGIC: &[u8; 9] = b"EZGBST002";
/// T-cycles in a frame.
const FRAME: u32 = DOTS_PER_LINE * LINES_PER_FRAME;
/// T-cycles to send a byte over the link: 8 bits at 8,192 Hz, or 32 times
/// faster on a CGB that asks for it.
const SERIAL_BYTE: u32 = 4096;
/// Bytes of link output kept for the command line.
const SERIAL_LOG: usize = 1 << 16;

pub struct Machine {
    pub cpu: Cpu,
    pub ppu: Ppu,
    pub apu: Apu,
    pub cart: Cartridge,
    pub cgb: bool,
    /// CGB double-speed mode (KEY1 bit 7).
    pub double_speed: bool,
    pub wram: [u8; 0x8000],
    /// SVBK as written; bank 0 selects 1.
    wram_bank: u8,
    pub hram: [u8; 0x7f],
    pub ie: u8,
    pub if_reg: u8,
    // Timer
    div_counter: u16,
    pub tima: u8,
    pub tma: u8,
    pub tac: u8,
    // PPU timing
    ppu_dot: u32,
    stat_irq_line: bool,
    /// CGB VRAM DMA (HDMA1-5): the next block, blocks left, and whether one
    /// goes at each HBlank.
    hdma_src: u16,
    hdma_dst: u16,
    hdma_left: u8,
    hdma_on: bool,
    // Joypad
    joyp: u8,
    /// Buttons held.
    buttons: u8,
    // Serial
    sb: u8,
    sc: u8,
    /// T-cycles until the byte under way is out.
    serial_left: u32,
    /// The first bytes sent out through the serial port (a link cable); the
    /// test ROMs report through it, so the CLI can print it.
    pub serial_out: Vec<u8>,
    /// KEY1 bit 0: the prepare-speed-switch flag, consumed by STOP.
    key1_armed: bool,
    /// Cheats: RAM writes fire before every frame, Game Genie codes patch ROM
    /// reads. Not part of a save state.
    cheats: Vec<Code>,
    rom_cheats: bool,

    // The clock, in T-cycles of the 4 MHz base clock. All 0 between frames.
    /// A machine cycle: 4, or 2 in double speed.
    cycle: u32,
    /// Passed since the devices were last brought up to date, and how much
    /// of it they can wait for.
    debt: u32,
    next: u32,
    /// Passed since the sound chip was.
    apu_debt: u32,
    /// Time the CPU owes for a DMA that held it up.
    stall: u32,
    /// Until this frame ends without a VBlank (the LCD is off).
    frame_left: u32,
    frame_done: bool,

    pub frames_run: u64,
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
            apu: Apu::new(if cgb { Model::Cgb } else { Model::Dmg }),
            cart,
            cgb,
            double_speed: false,
            wram: [0; 0x8000],
            wram_bank: 0,
            hram: [0; 0x7f],
            ie: 0,
            if_reg: 0,
            div_counter: 0,
            tima: 0,
            tma: 0,
            tac: 0,
            ppu_dot: 0,
            stat_irq_line: false,
            hdma_src: 0,
            hdma_dst: 0,
            hdma_left: 0,
            hdma_on: false,
            joyp: 0,
            buttons: 0,
            sb: 0,
            sc: 0,
            serial_left: 0,
            serial_out: Vec::new(),
            key1_armed: false,
            cheats: Vec::new(),
            rom_cheats: false,
            cycle: 4,
            debt: 0,
            next: 0,
            apu_debt: 0,
            stall: 0,
            frame_left: FRAME,
            frame_done: false,
            frames_run: 0,
        };
        m.reset();
        m
    }

    /// Switch the console off and on. The save RAM, the held buttons and the
    /// cheats stay.
    pub fn reset(&mut self) {
        self.cpu.post_boot(self.cgb);
        self.ppu.reset();
        self.apu.reset();
        self.cart.reset();
        self.wram.fill(0);
        self.hram.fill(0);
        self.wram_bank = 0;
        self.double_speed = false;
        self.key1_armed = false;
        self.cycle = 4;
        (self.ie, self.if_reg) = (0, 0x01);
        self.div_counter = 0;
        (self.tima, self.tma, self.tac) = (0, 0, 0);
        self.ppu_dot = 0;
        self.stat_irq_line = false;
        (self.hdma_src, self.hdma_dst, self.hdma_left, self.hdma_on) = (0, 0, 0, false);
        self.joyp = 0x30;
        (self.sb, self.sc, self.serial_left) = (0, 0, 0);
        self.serial_out.clear();
        (self.debt, self.apu_debt, self.stall) = (0, 0, 0);
        self.frames_run = 0;
    }

    /// Use these cheats and no others. RAM writes fire before every frame; a
    /// Game Genie code replaces what the CPU reads at its ROM address, but only
    /// when the cartridge would return its compare byte (when one is given).
    /// Neither is part of a save state.
    pub fn set_cheats(&mut self, codes: &[Code]) {
        self.cheats = codes.to_vec();
        self.rom_cheats = codes.iter().any(|c| matches!(c, Code::Rom { .. }));
    }

    /// The cartridge's byte at `addr`, or a Game Genie replacement.
    #[inline]
    fn rom_byte(&self, addr: u16) -> u8 {
        let byte = self.cart.read_rom(addr);
        if self.rom_cheats { self.patched(addr, byte) } else { byte }
    }

    #[cold]
    fn patched(&self, addr: u16, byte: u8) -> u8 {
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
                0xc000..=0xfdff => {
                    let at = self.wram_index(addr);
                    self.wram[at] = value;
                }
                0xff80..=0xfffe => self.hram[(addr - 0xff80) as usize] = value,
                _ => {}
            }
        }
    }

    // ---- Memory --------------------------------------------------------

    fn read_io(&mut self, addr: u16) -> u8 {
        let cgb = |v: u8| if self.cgb { v } else { 0xff };
        match addr & 0xff {
            0x00 => {
                // A held button of a selected half reads 0.
                let mut held = 0;
                if self.joyp & 0x10 == 0 {
                    held |= self.buttons & 0x0f;
                }
                if self.joyp & 0x20 == 0 {
                    held |= self.buttons >> 4;
                }
                0xc0 | self.joyp | (0x0f & !held)
            }
            0x01 => self.sb,
            0x02 => self.sc | if self.cgb { 0x7c } else { 0x7e },
            0x04 => {
                self.sync();
                (self.div_counter >> 8) as u8
            }
            0x05 => {
                self.sync();
                self.tima
            }
            0x06 => self.tma,
            0x07 => self.tac | 0xf8,
            0x0f => self.if_reg | 0xe0,
            0x10..=0x3f => {
                self.sync_apu();
                self.apu.read(addr)
            }
            0x40 => self.ppu.lcdc,
            0x41 => self.ppu.stat | 0x80,
            0x42 => self.ppu.scy,
            0x43 => self.ppu.scx,
            0x44 => self.ppu.ly,
            0x45 => self.ppu.lyc,
            0x47..=0x49 => self.ppu.palette(usize::from(addr & 0xff) - 0x47),
            0x4a => self.ppu.wy,
            0x4b => self.ppu.wx,
            // KEY1: bit 7 = current speed, bit 0 = switch armed.
            0x4d => cgb((self.double_speed as u8) << 7 | 0x7e | self.key1_armed as u8),
            0x4f => cgb(self.ppu.vbk | 0xfe),
            // Blocks left less one; bit 7 says none are under way.
            0x55 => cgb(self.hdma_left.wrapping_sub(1) & 0x7f | if self.hdma_on { 0 } else { 0x80 }),
            0x68 => cgb(self.ppu.cram_index(0)),
            0x69 => cgb(self.ppu.cram_read(0)),
            0x6a => cgb(self.ppu.cram_index(1)),
            0x6b => cgb(self.ppu.cram_read(1)),
            0x6c => cgb(self.ppu.opri | 0xfe),
            0x70 => cgb(self.wram_bank | 0xf8),
            _ => 0xff,
        }
    }

    fn write_io(&mut self, addr: u16, value: u8) {
        match addr & 0xff {
            0x00 => self.joyp = value & 0x30,
            0x01 => self.sb = value,
            0x0f => self.if_reg = value & 0x1f,
            0x42 => self.ppu.scy = value,
            0x43 => self.ppu.scx = value,
            0x47..=0x49 => self.ppu.set_palette(usize::from(addr & 0xff) - 0x47, value),
            0x4a => self.ppu.wy = value,
            0x4b => self.ppu.wx = value,
            0x10..=0x3f => {
                self.sync_apu();
                self.apu.write(addr, value);
            }
            _ => {
                // What is left changes when things happen.
                self.sync();
                self.write_clocked(addr, value);
                self.next = self.until_event();
            }
        }
    }

    fn write_clocked(&mut self, addr: u16, value: u8) {
        match addr & 0xff {
            0x02 => {
                self.sc = value & if self.cgb { 0x83 } else { 0x81 };
                if self.sc & 0x81 == 0x81 {
                    let fast = if self.sc & 2 != 0 { 32 } else { 1 };
                    self.serial_left = SERIAL_BYTE / fast / if self.double_speed { 2 } else { 1 };
                } else {
                    // The other side clocks it, and there is none.
                    self.serial_left = 0;
                }
            }
            0x04 => {
                // TIMA counts a falling bit of DIV; clearing it is one too.
                if self.tac & 4 != 0 && self.div_counter & 1 << (self.timer_shift() - 1) != 0 {
                    self.count_timer(1);
                }
                self.div_counter = 0;
                self.sync_apu();
                self.apu.div_reset();
            }
            0x05 => self.tima = value,
            0x06 => self.tma = value,
            0x07 => self.tac = value & 0x07,
            0x40 => {
                let was = self.ppu.lcd_enabled();
                self.ppu.lcdc = value;
                if was != self.ppu.lcd_enabled() {
                    // The line counter and the dot clock restart.
                    self.ppu.ly = 0;
                    self.ppu_dot = 0;
                    if was {
                        self.ppu.blank();
                    } else {
                        self.ppu.start_line(0);
                    }
                }
                self.update_stat_irq();
            }
            0x41 => {
                // Only bits 3-6 are writable.
                self.ppu.stat = (self.ppu.stat & 0x07) | (value & 0x78);
                self.update_stat_irq();
            }
            0x45 => {
                self.ppu.lyc = value;
                self.update_stat_irq();
            }
            0x46 => {
                // OAM DMA: 160 bytes from the given page. The CPU goes on, in
                // HRAM, and waits for it there.
                let src = (value as u16) << 8;
                for i in 0..160 {
                    self.ppu.oam[usize::from(i)] = self.dma_read(src + i);
                }
            }
            0x4d if self.cgb => self.key1_armed = value & 1 != 0,
            0x4f if self.cgb => self.ppu.vbk = value & 1,
            0x51 => self.hdma_src = self.hdma_src & 0x00ff | u16::from(value) << 8,
            0x52 => self.hdma_src = self.hdma_src & 0xff00 | u16::from(value & 0xf0),
            0x53 => self.hdma_dst = self.hdma_dst & 0x00ff | u16::from(value & 0x1f) << 8,
            0x54 => self.hdma_dst = self.hdma_dst & 0xff00 | u16::from(value & 0xf0),
            0x55 if self.cgb => {
                if self.hdma_on && value & 0x80 == 0 {
                    self.hdma_on = false; // stopped; what is left still reads
                    return;
                }
                self.hdma_left = (value & 0x7f) + 1;
                self.hdma_on = value & 0x80 != 0;
                if !self.hdma_on {
                    while self.hdma_left > 0 {
                        self.hdma_block();
                    }
                } else if !self.ppu.lcd_enabled() {
                    self.hdma_block();
                }
            }
            0x68 => self.ppu.set_cram_index(0, value),
            0x69 => self.ppu.cram_write(0, value),
            0x6a => self.ppu.set_cram_index(1, value),
            0x6b => self.ppu.cram_write(1, value),
            0x6c if self.cgb => self.ppu.opri = value & 1,
            0x70 if self.cgb => self.wram_bank = value & 7,
            _ => {}
        }
    }

    fn dma_read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7fff => self.rom_byte(addr),
            0x8000..=0x9fff => self.ppu.vram_read(addr),
            0xa000..=0xbfff => self.cart.read_ram(addr),
            _ => self.wram[self.wram_index(addr)],
        }
    }

    /// $C000-$CFFF is WRAM bank 0; $D000-$DFFF is the switchable bank. The
    /// same repeats from $E000.
    #[inline]
    fn wram_index(&self, addr: u16) -> usize {
        let bank = if addr & 0x1000 == 0 { 0 } else { usize::from(self.wram_bank.max(1)) };
        bank * 0x1000 + usize::from(addr & 0x0fff)
    }

    #[inline]
    fn read_byte(&mut self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7fff => self.rom_byte(addr),
            0x8000..=0x9fff => self.ppu.vram_read(addr),
            0xa000..=0xbfff => self.cart.read_ram(addr),
            0xc000..=0xfdff => self.wram[self.wram_index(addr)],
            0xff80..=0xfffe => self.hram[(addr - 0xff80) as usize],
            0xfe00..=0xfe9f => self.ppu.oam[(addr - 0xfe00) as usize],
            0xfea0..=0xfeff => 0,
            0xff00..=0xff7f => self.read_io(addr),
            0xffff => self.ie,
        }
    }

    #[inline]
    fn write_byte(&mut self, addr: u16, value: u8) {
        match addr {
            0x0000..=0x7fff => self.cart.write_rom(addr, value),
            0x8000..=0x9fff => self.ppu.vram_write(addr, value),
            0xa000..=0xbfff => self.cart.write_ram(addr, value),
            0xc000..=0xfdff => {
                let at = self.wram_index(addr);
                self.wram[at] = value;
            }
            0xff80..=0xfffe => self.hram[(addr - 0xff80) as usize] = value,
            0xfe00..=0xfe9f => self.ppu.oam[(addr - 0xfe00) as usize] = value,
            0xfea0..=0xfeff => {}
            0xff00..=0xff7f => self.write_io(addr, value),
            0xffff => self.ie = value,
        }
    }

    // ---- Clock ---------------------------------------------------------

    /// One machine cycle passes.
    #[inline(always)]
    fn tick(&mut self) {
        self.debt += self.cycle;
        if self.debt >= self.next {
            self.sync();
        }
    }

    /// Bring the timer, serial port and picture chip up to date.
    #[inline(never)]
    fn sync(&mut self) {
        let t = std::mem::take(&mut self.debt);
        self.apu_debt += t;
        self.run_timer(t);
        if self.serial_left > 0 {
            self.serial_left = self.serial_left.saturating_sub(t);
            if self.serial_left == 0 {
                if self.serial_out.len() < SERIAL_LOG {
                    self.serial_out.push(self.sb);
                }
                self.sb = 0xff; // nobody at the other end
                self.sc &= !0x80;
                self.if_reg |= irq::SERIAL;
            }
        }
        if self.ppu.lcd_enabled() {
            self.run_dots(t);
        }
        self.frame_left = self.frame_left.saturating_sub(t);
        self.frame_done |= self.frame_left == 0;
        self.next = self.until_event();
    }

    /// The same for the sound chip.
    fn sync_apu(&mut self) {
        self.sync();
        let t = std::mem::take(&mut self.apu_debt);
        self.apu.run(t);
    }

    /// T-cycles from now until something happens on its own.
    fn until_event(&self) -> u32 {
        let mut next = self.frame_left.max(1);
        if self.ppu.lcd_enabled() {
            let edge = match self.ppu_dot {
                0..TRANSFER_DOT => TRANSFER_DOT,
                TRANSFER_DOT..HBLANK_DOT => HBLANK_DOT,
                _ => DOTS_PER_LINE,
            };
            next = next.min(edge - self.ppu_dot);
        }
        if self.tac & 4 != 0 {
            let shift = self.timer_shift();
            let gone = u32::from(self.div_counter) & ((1 << shift) - 1);
            let left = ((256 - u32::from(self.tima)) << shift) - gone;
            next = next.min(if self.double_speed { left / 2 } else { left });
        }
        if self.serial_left > 0 {
            next = next.min(self.serial_left);
        }
        next
    }

    /// TIMA counts every 2^this CPU clocks.
    fn timer_shift(&self) -> u32 {
        [10, 4, 6, 8][usize::from(self.tac & 3)]
    }

    fn run_timer(&mut self, t: u32) {
        // Clocked by the CPU's clock, twice the base in double speed.
        let t = if self.double_speed { t * 2 } else { t };
        let before = u32::from(self.div_counter);
        self.div_counter = self.div_counter.wrapping_add(t as u16);
        if self.tac & 4 != 0 {
            let shift = self.timer_shift();
            self.count_timer(((before + t) >> shift) - (before >> shift));
        }
    }

    fn count_timer(&mut self, mut n: u32) {
        while n > 0 {
            let room = 256 - u32::from(self.tima);
            if n < room {
                self.tima += n as u8;
                return;
            }
            n -= room;
            self.tima = self.tma;
            self.if_reg |= irq::TIMER;
        }
    }

    fn run_dots(&mut self, t: u32) {
        let before = self.ppu_dot;
        self.ppu_dot += t;
        if before < HBLANK_DOT && self.ppu_dot >= HBLANK_DOT && self.hdma_on && self.ppu.ly < VBLANK_LINE {
            self.hdma_block();
        }
        while self.ppu_dot >= DOTS_PER_LINE {
            self.ppu_dot -= DOTS_PER_LINE;
            self.ppu.ly = (self.ppu.ly + 1) % LINES_PER_FRAME as u8;
            let ly = self.ppu.ly;
            if ly < VBLANK_LINE {
                self.ppu.start_line(ly);
            } else if ly == VBLANK_LINE {
                self.if_reg |= irq::VBLANK;
                self.frame_done = true;
            }
        }
        self.update_stat_irq();
    }

    /// Copy 16 bytes to VRAM. The CPU waits 8 microseconds for it.
    fn hdma_block(&mut self) {
        for i in 0..16 {
            let b = self.dma_read(self.hdma_src.wrapping_add(i));
            self.ppu.vram_write(0x8000 | (self.hdma_dst + i) & 0x1fff, b);
        }
        self.hdma_src = self.hdma_src.wrapping_add(16);
        self.hdma_dst = (self.hdma_dst + 16) & 0x1ff0;
        self.hdma_left -= 1;
        self.hdma_on &= self.hdma_left > 0;
        self.stall += 32;
    }

    /// Compute the STAT interrupt line from the current PPU state and raise
    /// it on a rising edge.
    fn update_stat_irq(&mut self) {
        let mode = self.ppu.dot_mode(self.ppu_dot);
        let lit = self.ppu.lcd_enabled();
        let same = self.ppu.ly == self.ppu.lyc;
        let stat = self.ppu.stat & 0x78 | u8::from(same) << 2 | mode as u8;
        self.ppu.stat = stat;
        let line = lit
            && (stat & 0x40 != 0 && same
                || stat & 0x08 != 0 && mode == Mode::HBlank
                || stat & 0x20 != 0 && mode == Mode::Oam
                || stat & 0x10 != 0 && mode == Mode::VBlank);
        if line && !self.stat_irq_line {
            self.if_reg |= irq::STAT;
        }
        self.stat_irq_line = line;
    }

    // ---- Interrupts and the frame loop ---------------------------------

    /// One instruction, one interrupt taken, or the time a stopped CPU has
    /// nothing to do in.
    #[inline(always)]
    fn step_cpu(&mut self, cpu: &mut Cpu) {
        let pending = self.if_reg & self.ie & 0x1f;
        if pending != 0 && (cpu.ime || cpu.halted) {
            cpu.halted = false;
            if cpu.ime {
                self.interrupt(cpu, pending);
            }
        }
        if cpu.halted || cpu.stopped {
            self.sleep(cpu);
            return;
        }
        cpu.step(self);
        // HALT with IME clear and an interrupt already pending does not stop
        // the CPU: the halt bug makes the next fetch not advance PC.
        if cpu.halted && !cpu.ime && self.if_reg & self.ie & 0x1f != 0 {
            cpu.halted = false;
            cpu.halt_bug = true;
        }
        if self.stall > 0 {
            for _ in 0..std::mem::take(&mut self.stall) / self.cycle {
                self.tick();
            }
        }
    }

    /// Push PC and go to the vector: 5 machine cycles.
    fn interrupt(&mut self, cpu: &mut Cpu, pending: u8) {
        cpu.ime = false;
        cpu.ei_pending = 0;
        for byte in [(cpu.pc >> 8) as u8, cpu.pc as u8] {
            cpu.sp = cpu.sp.wrapping_sub(1);
            self.write_byte(cpu.sp, byte);
        }
        let bit = pending.trailing_zeros() as u16;
        self.if_reg &= !(1 << bit);
        cpu.pc = 0x40 + bit * 8;
        for _ in 0..5 {
            self.tick();
        }
    }

    fn sleep(&mut self, cpu: &mut Cpu) {
        if cpu.stopped {
            // STOP: a CGB speed switch when KEY1 armed it (CGB only);
            // otherwise the CPU sleeps until a button is pressed.
            if self.cgb && self.key1_armed {
                self.sync();
                self.key1_armed = false;
                self.double_speed = !self.double_speed;
                self.cycle = if self.double_speed { 2 } else { 4 };
                self.div_counter = 0;
                self.next = self.until_event();
                cpu.stopped = false;
                return;
            }
            if self.buttons != 0 {
                cpu.stopped = false;
                return;
            }
        }
        // Straight to the next event, in whole machine cycles.
        self.debt += (self.next - self.debt).next_multiple_of(self.cycle);
        self.sync();
    }

    /// Run until the next VBlank, or for a frame's time with the LCD off.
    pub fn run_frame(&mut self) {
        // Cheats are written before every frame, so the game cannot change
        // them for long.
        self.apply_cheats();
        self.frame_left = FRAME;
        self.frame_done = false;
        self.next = self.until_event();
        let mut cpu = std::mem::take(&mut self.cpu);
        while !self.frame_done {
            self.step_cpu(&mut cpu);
        }
        self.cpu = cpu;
        self.settle();
        self.frames_run += 1;
    }

    /// Bring everything up to date.
    fn settle(&mut self) {
        self.sync_apu();
        self.cart.run_clock(FRAME - self.frame_left);
    }

    /// Step one instruction (for tests).
    pub fn step(&mut self) {
        self.frame_left = FRAME;
        self.next = self.until_event();
        let mut cpu = std::mem::take(&mut self.cpu);
        self.step_cpu(&mut cpu);
        self.cpu = cpu;
        self.settle();
    }

    /// Append the sound made since the last call to `out`: 44.1 kHz stereo,
    /// left and right in turn.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        self.apu.drain_into(out);
    }

    /// The sound made since the last call.
    pub fn drain_samples(&mut self) -> Vec<i16> {
        let mut out = Vec::new();
        self.drain_into(&mut out);
        out
    }

    /// The picture, 0x00RRGGBB, row by row.
    pub fn frame(&self) -> &[u32] {
        &self.ppu.frame
    }

    /// The buttons held, as the `button` constants.
    pub fn set_buttons(&mut self, mask: u8) {
        let new = mask & !self.buttons;
        self.buttons = mask;
        // A press on a selected half interrupts.
        if self.joyp & 0x10 == 0 && new & 0x0f != 0 || self.joyp & 0x20 == 0 && new & 0xf0 != 0 {
            self.if_reg |= irq::JOYPAD;
        }
    }

    // ---- Save states ---------------------------------------------------

    /// The whole machine between two frames, with its picture.
    pub fn save(&self) -> Vec<u8> {
        let mut state = self.snapshot_into(Vec::new());
        let mut w = Writer { bytes: std::mem::take(&mut state) };
        w.u32s(&self.ppu.frame);
        w.bytes
    }

    /// The same without the picture, for rewind, into an old buffer.
    pub fn snapshot_into(&self, mut buffer: Vec<u8>) -> Vec<u8> {
        buffer.clear();
        let mut w = Writer { bytes: buffer };
        w.bytes(STATE_MAGIC);
        w.u64(self.cart.rom_id);
        w.bool(self.cgb);
        let c = &self.cpu;
        w.bytes(&[c.a, c.f, c.b, c.c, c.d, c.e, c.h, c.l]);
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
        w.bytes(&[self.wram_bank, self.ie, self.if_reg]);
        w.u16(self.div_counter);
        w.bytes(&[self.tima, self.tma, self.tac]);
        w.u32(self.ppu_dot);
        w.bool(self.stat_irq_line);
        w.u16(self.hdma_src);
        w.u16(self.hdma_dst);
        w.u8(self.hdma_left);
        w.bool(self.hdma_on);
        w.bytes(&[self.joyp, self.buttons, self.sb, self.sc]);
        w.u32(self.serial_left);
        w.u64(self.frames_run);
        self.ppu.save(&mut w);
        self.cart.save(&mut w);
        self.apu.save(&mut w);
        w.bytes
    }

    /// Take back what [`Self::save`] or [`Self::snapshot_into`] gave. After an
    /// error the machine is only good for another load or a reset.
    pub fn load(&mut self, data: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(data);
        let magic = r.bytes(9)?;
        if magic != STATE_MAGIC {
            return Err(if magic.starts_with(b"EZGBST") {
                "this save state is from another version of ezgb".into()
            } else {
                "not an ezgb save state".into()
            });
        }
        if r.u64()? != self.cart.rom_id {
            return Err("this save state belongs to another game".into());
        }
        if r.bool()? != self.cgb {
            return Err("this save state is from the other kind of Game Boy (see --system)".into());
        }
        let c = &mut self.cpu;
        for reg in [&mut c.a, &mut c.f, &mut c.b, &mut c.c, &mut c.d, &mut c.e, &mut c.h, &mut c.l] {
            *reg = r.u8()?;
        }
        c.sp = r.u16()?;
        c.pc = r.u16()?;
        c.ime = r.bool()?;
        c.ei_pending = r.u8()?;
        c.halted = r.bool()?;
        c.stopped = r.bool()?;
        c.halt_bug = r.bool()?;
        self.double_speed = r.bool()?;
        self.cycle = if self.double_speed { 2 } else { 4 };
        self.key1_armed = r.bool()?;
        self.wram.copy_from_slice(r.bytes(0x8000)?);
        self.hram.copy_from_slice(r.bytes(0x7f)?);
        self.wram_bank = r.u8()? & 7;
        self.ie = r.u8()?;
        self.if_reg = r.u8()?;
        self.div_counter = r.u16()?;
        self.tima = r.u8()?;
        self.tma = r.u8()?;
        self.tac = r.u8()?;
        self.ppu_dot = r.u32()? % DOTS_PER_LINE;
        self.stat_irq_line = r.bool()?;
        self.hdma_src = r.u16()?;
        self.hdma_dst = r.u16()? & 0x1ff0;
        self.hdma_left = r.u8()?;
        self.hdma_on = r.bool()? && self.hdma_left > 0;
        self.joyp = r.u8()?;
        self.buttons = r.u8()?;
        self.sb = r.u8()?;
        self.sc = r.u8()?;
        self.serial_left = r.u32()?;
        self.frames_run = r.u64()?;
        self.ppu.load(&mut r)?;
        self.cart.load(&mut r)?;
        self.apu.load(&mut r)?;
        (self.debt, self.apu_debt, self.stall) = (0, 0, 0);
        if r.at_end() {
            self.ppu.blank(); // the next frame draws it
        } else {
            for px in &mut self.ppu.frame {
                *px = r.u32()?;
            }
        }
        r.finish()
    }
}

impl Bus for Machine {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        let v = self.read_byte(addr);
        self.tick();
        v
    }
    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        self.write_byte(addr, value);
        self.tick();
    }
    #[inline]
    fn idle(&mut self) {
        self.tick();
    }
}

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
        // The CPU starts at 0x100: NOP, JP 0150, then the program.
        for _ in 0..100 {
            m.step();
        }
        assert_eq!(m.wram[0], 0x42);
        for _ in 0..3 {
            m.run_frame();
        }
        assert!(m.frames_run >= 3);
        assert_eq!(m.frame().len(), crate::ppu::SCREEN_W * crate::ppu::SCREEN_H);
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
            m.tick(); // 4 T-cycles each -> 128 T-cycles
        }
        m.sync();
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
        m.cycle = 2;
        for _ in 0..32 {
            m.tick(); // 32 machine cycles = 128 CPU T (64 base T)
        }
        m.sync();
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
        m.wram[0x1016] = 0;
        m.run_frame();
        assert_eq!(m.wram[0x1016], 0xff);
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

    /// A write and a read as the program would do them, without the time.
    fn poke(m: &mut Machine, addr: u16, value: u8) {
        m.write_byte(addr, value);
    }

    #[test]
    fn only_held_buttons_read_as_held() {
        let mut m = Machine::new(tiny_rom(&[0x18, 0xfe]));
        poke(&mut m, 0xff00, 0x10); // the buttons
        assert_eq!(m.read_byte(0xff00), 0xdf, "nothing held");
        m.if_reg = 0;
        m.set_buttons(button::START | button::A | button::LEFT);
        assert_eq!(m.read_byte(0xff00), 0xd6);
        assert_eq!(m.if_reg, irq::JOYPAD);
        poke(&mut m, 0xff00, 0x20); // the D-pad
        assert_eq!(m.read_byte(0xff00), 0xed);
    }

    #[test]
    fn stat_says_when_ly_is_lyc() {
        let mut m = Machine::new(tiny_rom(&[0x18, 0xfe]));
        poke(&mut m, 0xff45, 7);
        poke(&mut m, 0xff41, 0x40);
        m.if_reg = 0;
        let mut seen = Vec::new();
        for _ in 0..3000 {
            m.step();
            if m.read_byte(0xff41) & 4 != 0 {
                seen.push(m.ppu.ly);
            }
        }
        seen.dedup();
        assert_eq!(seen, [7]);
        assert_eq!(m.if_reg & irq::STAT, irq::STAT);
    }

    #[test]
    fn a_frame_is_a_frame_long_at_either_speed() {
        for double in [false, true] {
            // DIV counts CPU clocks: 70224 or twice that, over 256.
            for program in [&[0x18, 0xfe][..], &[0x76, 0x18, 0xfd], &[0x3e, 0, 0xe0, 0x40, 0x18, 0xfe]] {
                let mut m = Machine::new(cgb_rom(program));
                m.double_speed = double;
                m.cycle = if double { 2 } else { 4 };
                m.run_frame();
                m.run_frame();
                let before = m.div_counter;
                for _ in 0..7 {
                    m.run_frame();
                }
                let clocks = u32::from(m.div_counter.wrapping_sub(before));
                let want = 7 * FRAME * if double { 2 } else { 1 };
                let off = (want % 0x10000).abs_diff(clocks);
                assert!(!(64..=0xffc0).contains(&off), "{double} {program:x?}: {off} clocks off");
            }
        }
    }

    #[test]
    fn hdma_copies_at_once_or_a_block_a_line() {
        let mut m = Machine::new(cgb_rom(&[0x18, 0xfe]));
        for (i, b) in m.wram[..0x100].iter_mut().enumerate() {
            *b = i as u8 ^ 0x5a;
        }
        let from = |m: &mut Machine, dst: u8, go: u8| {
            for (reg, v) in [(0x51, 0xc0), (0x52, 0x0f), (0x53, dst), (0x54, 0x07), (0x55, go)] {
                poke(m, 0xff00 + reg, v);
            }
        };
        m.ppu.vbk = 1;
        from(&mut m, 0x01, 0x01); // 32 bytes at once, to bank 1
        assert_eq!(m.ppu.vram[0x2100..0x2120], m.wram[..0x20]);
        assert_eq!(m.ppu.vram[0x2120], 0);
        assert_eq!(m.read_byte(0xff55), 0xff, "done");
        assert_eq!(std::mem::take(&mut m.stall), 64);
        m.ppu.vbk = 0;
        from(&mut m, 0x02, 0x82); // 48 bytes, one block each HBlank
        assert_eq!(m.read_byte(0xff55), 0x02);
        let line = |m: &mut Machine| {
            let ly = m.ppu.ly;
            while m.ppu.ly == ly {
                m.step();
            }
        };
        line(&mut m);
        assert_eq!(m.ppu.vram[0x200..0x210], m.wram[..0x10]);
        assert_eq!((m.ppu.vram[0x210], m.read_byte(0xff55)), (0, 0x01));
        poke(&mut m, 0xff55, 0); // stop
        line(&mut m);
        assert_eq!((m.ppu.vram[0x210], m.read_byte(0xff55)), (0, 0x81));
    }

    #[test]
    fn the_window_hears_the_game() {
        // What the front end plays comes from drain_samples.
        let mut m = Machine::new(tiny_rom(&[0x18, 0xfe]));
        for (reg, v) in [(0x24, 0x77), (0x25, 0x11), (0x12, 0xf0), (0x13, 0x00), (0x14, 0x86)] {
            poke(&mut m, 0xff00 + reg, v);
        }
        m.run_frame();
        m.run_frame();
        let s = m.drain_samples();
        // The first frame starts at line 0, so it is ten lines short.
        assert!((2840..=2870).contains(&s.len()), "{}", s.len());
        assert!(s.iter().any(|&v| v > 3000), "silent");
        assert!(m.drain_samples().is_empty());
    }

    #[test]
    fn a_state_carries_on_exactly() {
        // A busy program: the timer interrupt, HALT, sound and an HBlank DMA.
        let program = [
            0x3e, 0x05, 0xe0, 0x07, 0xe0, 0xff, 0x3e, 0xc0, 0xe0, 0x51, 0x3e, 0xa0, 0xe0, 0x55, 0xfb, // set up
            0x76, 0x34, 0x23, 0xe0, 0x13, 0x18, 0xf9, // HALT; INC (HL); INC HL; NR13; loop
        ];
        let mut m = Machine::new(cgb_rom(&program));
        for _ in 0..5 {
            m.run_frame();
        }
        let state = m.save();
        assert_eq!(m.snapshot_into(vec![1; 9]), state[..state.len() - 4 * m.frame().len()]);
        let mut other = Machine::new(cgb_rom(&program));
        other.load(&state).unwrap();
        for _ in 0..5 {
            m.run_frame();
            other.run_frame();
        }
        assert!(m.save() == other.save());
        assert!(other.load(&state[..state.len() - 1]).is_err());
    }

    #[test]
    fn an_illegal_opcode_hangs_the_console_not_the_program() {
        let mut m = Machine::new(tiny_rom(&[0xd3]));
        m.run_frame();
        m.run_frame();
        assert_eq!((m.cpu.pc, m.frames_run), (0x150, 2));
    }
}

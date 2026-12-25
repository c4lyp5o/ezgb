//! Game Boy Advance: the ARM7TDMI core ([`crate::arm7`]), its bus and memory
//! map, DMA, timers and interrupts, and the line and frame timing around the
//! picture ([`crate::gba_ppu`]) and the sound ([`crate::gba_sound`]).
//!
//! The clock only moves when the CPU or a DMA uses the bus or works without
//! it. Whatever happens by itself (the ends of lines, timers that overflow,
//! the serial port) has a due time, and the CPU runs freely until the first
//! of them. Timers nobody waits for are worked out when read, the sound chip
//! catches up when its registers are used, and a halted CPU skips straight to
//! the next event.

use crate::arm7::{self, Arm7, ArmBus};
use crate::cheat::Code;
use crate::gba_bios;
pub use crate::gba_cart::{GbaCart, SaveKind};
use crate::gba_ppu::{GbaPpu, Video};
pub use crate::gba_ppu::{SCREEN_H, SCREEN_W};
use crate::gba_sound::GbaSound;
use crate::state::{Reader, Writer};

/// CPU cycles a second.
pub const CLOCK_HZ: u32 = 16_777_216;
const CYCLES_PER_LINE: u32 = 1232;
/// When in a line the HBlank flag comes on.
const HBLANK_AT: u32 = 1006;
const LINES_VISIBLE: u16 = 160;
const LINES_PER_FRAME: u16 = 228;
pub const CYCLES_PER_FRAME: u32 = CYCLES_PER_LINE * LINES_PER_FRAME as u32;

pub const STATE_MAGIC: &[u8; 9] = b"EZGBAST03";

/// Register offsets from 0x04000000.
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
    /// Bits that change the memory's speed.
    pub const WAITCNT: u32 = 0x204;
    pub const POSTFLG: u32 = 0x300;
    pub const KEYCNT: u32 = 0x132;
    pub const SIOCNT: u32 = 0x128;
    pub const RCNT: u32 = 0x134;
    pub const DMA0SAD: u32 = 0x0b0;
    pub const DMA0DAD: u32 = 0x0b4;
    pub const DMA0CNT_L: u32 = 0x0b8;
    pub const DMA0CNT_H: u32 = 0x0ba;
    /// The Game Boy's channels, control, wave RAM and the two queues.
    pub const SOUND_BASE: u32 = 0x060;
    pub const SOUND_END: u32 = 0x0a8;
    pub const TM0CNT_L: u32 = 0x100;
    pub const TM0CNT_H: u32 = 0x102;
    pub const TM1CNT_L: u32 = 0x104;
    pub const TM1CNT_H: u32 = 0x106;
    pub const KEYINPUT: u32 = 0x130;
    pub const IE: u32 = 0x200;
    pub const IF: u32 = 0x202;
    pub const IME: u32 = 0x208;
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

#[derive(Clone, Copy, Default, Debug)]
struct Dma {
    src: u32,
    dst: u32,
    count: u32,
}

/// A timer counted `count` at `since`; what it counts now follows from that.
#[derive(Clone, Copy, Default, Debug)]
struct Timer {
    reload: u16,
    control: u16,
    count: u32,
    since: u64,
}

const TIMER_ON: u16 = 0x80;
const NEVER: u64 = u64::MAX;

impl Timer {
    fn on(&self) -> bool {
        self.control & TIMER_ON != 0
    }
    /// Counts overflows of the timer before it, not time.
    fn cascades(&self) -> bool {
        self.control & 4 != 0
    }
    fn shift(&self) -> u32 {
        [0, 6, 8, 10][usize::from(self.control & 3)]
    }
    /// Bring `count` up to `now`.
    fn catch_up(&mut self, now: u64) {
        if self.on() && !self.cascades() {
            let ticks = (now - self.since) >> self.shift();
            self.since += ticks << self.shift();
            let v = u64::from(self.count) + ticks;
            self.count = if v > 0xffff {
                let reload = u64::from(self.reload);
                (reload + (v - 0x10000) % (0x10000 - reload)) as u32
            } else {
                v as u32
            };
        }
    }
    fn overflows_at(&self) -> u64 {
        self.since + (u64::from(0x10000 - self.count) << self.shift())
    }
}

/// What a bus access costs, by the top four bits of a 28-bit address.
struct Costs {
    /// 16-bit and 32-bit accesses anywhere.
    one: [u8; 16],
    two: [u8; 16],
    /// The same for the one after the last, in the cartridge.
    next_one: [u8; 16],
    next_two: [u8; 16],
}

impl Costs {
    fn new(waitcnt: u16) -> Self {
        let mut one = [1, 1, 3, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut two = [1, 1, 6, 1, 1, 2, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut next_one = one;
        let mut next_two = two;
        let wait = |bits: u16| [5, 4, 3, 9][usize::from(bits & 3)];
        for (i, slow) in [3, 5, 9].into_iter().enumerate() {
            let first = wait(waitcnt >> (2 + 3 * i));
            let next = if waitcnt >> (4 + 3 * i) & 1 != 0 { 2 } else { slow };
            for region in [8 + 2 * i, 9 + 2 * i] {
                (one[region], two[region]) = (first, first + next);
                (next_one[region], next_two[region]) = (next, 2 * next);
            }
        }
        for table in [&mut one, &mut two, &mut next_one, &mut next_two] {
            table[14] = wait(waitcnt);
            table[15] = wait(waitcnt);
        }
        Self { one, two, next_one, next_two }
    }
}

#[inline(always)]
fn get16<const N: usize>(m: &[u8; N], at: usize) -> u16 {
    u16::from_le_bytes([m[at], m[at + 1]])
}
#[inline(always)]
fn get32<const N: usize>(m: &[u8; N], at: usize) -> u32 {
    u32::from_le_bytes([m[at], m[at + 1], m[at + 2], m[at + 3]])
}
#[inline(always)]
fn put16<const N: usize>(m: &mut [u8; N], at: usize, v: u16) {
    m[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
#[inline(always)]
fn put32<const N: usize>(m: &mut [u8; N], at: usize, v: u32) {
    m[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn zeroed<const N: usize>() -> Box<[u8; N]> {
    vec![0; N].into_boxed_slice().try_into().expect("the length is N")
}

/// 96 KiB of VRAM; the last 32 KiB show twice, and the lot repeats.
#[inline(always)]
fn vram_at(addr: u32) -> usize {
    let at = addr as usize & 0x1ffff;
    if at >= 0x18000 { at - 0x8000 } else { at }
}

/// The BIOS address where an interrupt handler returns to. Without a BIOS
/// image it holds a call the machine knows.
pub(crate) const IRQ_RETURN: u32 = 0x138;
pub(crate) const SWI_IRQ_RETURN: u32 = 0xff;
/// Where the BIOS and the game's interrupt handler agree on what happened.
pub(crate) const IRQ_FLAGS: usize = 0x7ff8;

/// The bus half of the machine: everything the CPU core touches.
pub struct GbaBus {
    pub cart: GbaCart,
    /// A real BIOS image, or empty: then [`gba_bios`] stands in for it.
    bios: Vec<u8>,
    pub ewram: Box<[u8; 0x40000]>,
    pub iwram: Box<[u8; 0x8000]>,
    pub vram: Box<[u8; 0x18000]>,
    pub palette: Box<[u8; 0x400]>,
    pub oam: Box<[u8; 0x400]>,
    /// The registers as last written, and the flags the hardware sets.
    pub io: Box<[u16; 0x200]>,
    pub ppu: GbaPpu,
    pub sound: GbaSound,
    dma: [Dma; 4],
    timers: [Timer; 4],

    /// Cycles since power on.
    now: u64,
    /// When the first event is due, and until when the CPU may run freely
    /// (earlier, when something needs the machine's attention).
    event: u64,
    until: u64,
    line_due: u64,
    timer_due: [u64; 4],
    serial_due: u64,
    /// How far the sound chip has got.
    sound_at: u64,
    hblank: bool,
    frame_done: bool,

    costs: Costs,
    /// WAITCNT bit 14: the cartridge is read ahead while the bus is free.
    prefetch: bool,
    /// Cycles of reading ahead not used yet.
    ahead: u32,
    /// Whether the next fetch follows the last one.
    follows: bool,
    /// The region the CPU runs in.
    code: u8,
    /// What the bus still holds: the last instruction fetched, and what the
    /// BIOS last fetched.
    latch: u32,
    pub(crate) bios_latch: u32,

    pub(crate) pending_swi: Option<u32>,
    /// An enabled interrupt waits, and the master switch is on.
    irq_line: bool,
    pub(crate) halted: bool,
    /// Halted by the Stop call: only a button (or the cartridge) wakes it.
    pub(crate) stopped: bool,
    /// The interrupts a BIOS wait call waits for, and where it was called.
    pub(crate) wait: u16,
    pub(crate) wait_pc: u32,
    pub frames_run: u64,
}

impl GbaBus {
    fn new(cart: GbaCart, bios: Vec<u8>) -> Self {
        Self {
            cart,
            bios,
            ewram: zeroed(),
            iwram: zeroed(),
            vram: zeroed(),
            palette: zeroed(),
            oam: zeroed(),
            io: Box::new([0; 0x200]),
            ppu: GbaPpu::new(),
            sound: GbaSound::new(),
            dma: [Dma::default(); 4],
            timers: [Timer::default(); 4],
            now: 0,
            event: 0,
            until: 0,
            line_due: 0,
            timer_due: [NEVER; 4],
            serial_due: NEVER,
            sound_at: 0,
            hblank: false,
            frame_done: false,
            costs: Costs::new(0),
            prefetch: false,
            ahead: 0,
            follows: false,
            code: 0,
            latch: 0,
            bios_latch: 0,
            pending_swi: None,
            irq_line: false,
            halted: false,
            stopped: false,
            wait: 0,
            wait_pc: 0,
            frames_run: 0,
        }
    }

    pub fn has_bios(&self) -> bool {
        !self.bios.is_empty()
    }

    fn reset(&mut self) {
        for m in [&mut self.ewram[..], &mut self.iwram[..], &mut self.vram[..], &mut self.palette[..], &mut self.oam[..]] {
            m.fill(0);
        }
        let keys = self.reg(io::KEYINPUT);
        self.reset_registers();
        self.io[io::KEYINPUT as usize / 2] = if keys == 0 { 0x3ff } else { keys };
        self.io[io::POSTFLG as usize / 2] = 1;
        self.sound.reset();
        self.cart.reset();
        self.ppu.frame.fill(0);
        (self.now, self.sound_at) = (0, 0);
        (self.line_due, self.hblank) = (u64::from(HBLANK_AT), false);
        self.serial_due = NEVER;
        self.costs = Costs::new(0);
        self.prefetch = false;
        (self.ahead, self.follows, self.code) = (0, false, 0);
        (self.latch, self.bios_latch) = (0, 0xe129_f000);
        self.pending_swi = None;
        (self.irq_line, self.halted, self.stopped) = (false, false, false);
        (self.wait, self.wait_pc) = (0, 0);
        self.frames_run = 0;
        self.plan_timers();
    }

    /// The registers as the BIOS leaves them, but for the keys.
    pub(crate) fn reset_registers(&mut self) {
        let keep = [io::KEYINPUT, io::DISPSTAT, io::VCOUNT].map(|r| (r, self.reg(r)));
        self.io.fill(0);
        for (r, v) in keep {
            self.io[r as usize / 2] = v;
        }
        self.io[io::DISPSTAT as usize / 2] &= 7;
        for r in [io::BG2PA, io::BG2PA + 6, io::BG2PA + 0x10, io::BG2PA + 0x16] {
            self.io[r as usize / 2] = 0x100;
        }
        self.io[io::RCNT as usize / 2] = 0x8000;
        self.io[io::DISPCNT as usize / 2] = 0x80;
        self.dma = [Dma::default(); 4];
        self.timers = [Timer::default(); 4];
        self.update_irq();
        self.set_waits();
        self.plan_timers();
    }

    #[inline(always)]
    pub(crate) fn reg(&self, off: u32) -> u16 {
        self.io[(off as usize / 2) & 0x1ff]
    }

    // ---- time ------------------------------------------------------------

    /// A bus access that is not a fetch took `cycles`.
    #[inline(always)]
    fn spend(&mut self, cycles: u8) {
        self.now += u64::from(cycles);
        // The cartridge is read ahead meanwhile, or loses its place.
        if self.prefetch {
            self.ahead += u32::from(cycles);
        } else {
            self.follows = false;
        }
    }

    /// The same for an access to the cartridge.
    #[inline(always)]
    fn spend_rom(&mut self, cycles: u8) {
        self.now += u64::from(cycles);
        (self.ahead, self.follows) = (0, false);
    }

    /// A fetch from the cartridge.
    #[inline(always)]
    fn spend_fetch(&mut self, first: u8, next: u8) {
        if !self.follows {
            self.follows = true;
            self.now += u64::from(first);
        } else if self.ahead == 0 {
            self.now += u64::from(next);
        } else {
            // It holds eight halfwords and hands over one a cycle.
            let ahead = self.ahead.min(4 * u32::from(next));
            let used = ahead.min(u32::from(next) - 1);
            self.ahead = ahead - used;
            self.now += u64::from(u32::from(next) - used);
        }
    }

    /// Have the machine look at things before the next instruction.
    pub(crate) fn attend(&mut self) {
        self.until = 0;
    }

    /// Work out when the next event is due.
    fn plan(&mut self) {
        self.event = self.timer_due.iter().fold(self.line_due.min(self.serial_due), |a, &b| a.min(b));
        self.until = self.until.min(self.event);
    }

    /// Everything due by now, in order.
    fn run_events(&mut self) {
        while self.now >= self.event {
            let due = self.event;
            if self.line_due == due {
                self.line_event();
            } else if self.serial_due == due {
                self.serial_done();
            } else if let Some(t) = self.timer_due.iter().position(|&at| at == due) {
                self.overflow(t, due);
            }
            self.plan();
        }
    }

    /// A line's visible part or its HBlank is over.
    fn line_event(&mut self) {
        const STAT: usize = io::DISPSTAT as usize / 2;
        self.hblank = !self.hblank;
        if self.hblank {
            self.line_due += u64::from(CYCLES_PER_LINE - HBLANK_AT);
            let line = self.reg(io::VCOUNT);
            self.io[STAT] |= 2;
            if self.io[STAT] & 0x10 != 0 {
                self.raise(irq::HBLANK);
            }
            if line < LINES_VISIBLE {
                let video = Video { vram: &self.vram, palette: &self.palette, oam: &self.oam, io: &self.io };
                self.ppu.draw_line(usize::from(line), &video);
                self.trigger_dma(2);
            }
            return;
        }
        self.line_due += u64::from(HBLANK_AT);
        self.io[STAT] &= !2;
        let line = (self.reg(io::VCOUNT) + 1) % LINES_PER_FRAME;
        self.io[io::VCOUNT as usize / 2] = line;
        self.match_line();
        match line {
            0 => {
                for (bg, axis) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    self.ppu.latch(&self.io, bg, axis);
                }
            }
            LINES_VISIBLE => {
                self.io[STAT] |= 1;
                if self.io[STAT] & 8 != 0 {
                    self.raise(irq::VBLANK);
                }
                self.trigger_dma(1);
                self.frames_run += 1;
                self.frame_done = true;
            }
            227 => self.io[STAT] &= !1,
            _ => {}
        }
        // DMA 3 can take in video, a line at a time.
        if (2..=162).contains(&line) && self.reg(io::DMA0CNT_H + 36) & 0xb000 == 0xb000 {
            if line == 162 {
                self.io[(io::DMA0CNT_H + 36) as usize / 2] &= !0x8000;
            } else {
                self.run_dma(3);
            }
        }
    }

    /// The flag and interrupt for the line DISPSTAT names.
    fn match_line(&mut self) {
        let stat = self.reg(io::DISPSTAT);
        let hit = stat >> 8 == self.reg(io::VCOUNT);
        self.io[io::DISPSTAT as usize / 2] = stat & !4 | u16::from(hit) << 2;
        if hit && stat & 4 == 0 && stat & 0x20 != 0 {
            self.raise(irq::VCOUNT);
        }
    }

    // ---- interrupts ------------------------------------------------------

    pub(crate) fn raise(&mut self, bits: u16) {
        self.io[io::IF as usize / 2] |= bits;
        self.update_irq();
    }

    fn update_irq(&mut self) {
        self.irq_line = self.reg(io::IME) & 1 != 0 && self.requested();
        if self.irq_line {
            self.attend();
        }
    }

    /// Whether an interrupt is there that would end a halt.
    fn requested(&self) -> bool {
        let wakes = if self.stopped { irq::KEYPAD | irq::GAMEPAK | irq::SIO } else { !0 };
        self.reg(io::IE) & self.reg(io::IF) & wakes != 0
    }

    fn check_keys(&mut self) {
        let (control, held) = (self.reg(io::KEYCNT), !self.reg(io::KEYINPUT) & 0x3ff);
        let wanted = control & 0x3ff;
        let hit = if control & 0x8000 != 0 { held & wanted == wanted } else { held & wanted != 0 };
        if control & 0x4000 != 0 && hit {
            self.raise(irq::KEYPAD);
        }
    }

    /// The serial port has sent what it had, with nobody at the other end.
    fn serial_done(&mut self) {
        self.serial_due = NEVER;
        self.io[0x120 / 2..0x128 / 2].fill(0xffff);
        if self.reg(io::SIOCNT) & 0x3000 == 0x2000 {
            self.io[0x120 / 2] = self.io[0x12a / 2]; // what this player sent
        }
        self.io[io::SIOCNT as usize / 2] &= !0x80;
        if self.reg(io::SIOCNT) & 0x4000 != 0 {
            self.raise(irq::SIO);
        }
    }

    // ---- timers ----------------------------------------------------------

    /// The queue timer `t` empties, if anything comes of it.
    fn feeds_sound(&self, t: usize) -> bool {
        t < 2
            && self.sound.apu.power_on()
            && (0..2).any(|i| {
                self.sound.fifo_timer(i) == t && (self.sound.fifo_on(i) || self.queue_dma(i).is_some())
            })
    }

    /// Handle the overflows due by now, before anything about timers changes.
    fn settle_timers(&mut self) {
        while let Some(t) = (0..4).filter(|&t| self.timer_due[t] <= self.now).min_by_key(|&t| self.timer_due[t]) {
            self.overflow(t, self.timer_due[t]);
        }
    }

    /// Work out when timers overflow. Only those somebody waits for count.
    fn plan_timers(&mut self) {
        self.settle_timers();
        for t in &mut self.timers {
            t.catch_up(self.now);
        }
        self.await_timers();
    }

    fn await_timers(&mut self) {
        for t in 0..4 {
            let timer = &self.timers[t];
            let next_counts = self.timers.get(t + 1).is_some_and(|n| n.on() && n.cascades());
            let awaited = timer.control & 0x40 != 0 || next_counts || self.feeds_sound(t);
            self.timer_due[t] =
                if timer.on() && !timer.cascades() && awaited { timer.overflows_at() } else { NEVER };
        }
        self.plan();
    }

    fn write_timer(&mut self, t: usize, value: u16) {
        self.settle_timers();
        self.timers[t].catch_up(self.now);
        let timer = &mut self.timers[t];
        let was_on = timer.on();
        if !was_on || timer.cascades() {
            timer.since = self.now;
        }
        // The first timer has nothing to count but time.
        timer.control = value & if t == 0 { 0xc3 } else { 0xc7 };
        if !was_on && timer.on() {
            timer.count = u32::from(timer.reload);
        }
        self.plan_timers();
    }

    /// Timer `t` went past 0xFFFF at `due`.
    fn overflow(&mut self, t: usize, due: u64) {
        let timer = &mut self.timers[t];
        timer.count = u32::from(timer.reload);
        timer.since = due;
        if !timer.cascades() {
            self.timer_due[t] = timer.overflows_at();
        }
        if timer.control & 0x40 != 0 {
            self.raise(irq::TIMER0 << t);
        }
        if self.feeds_sound(t) {
            self.sync_sound(due);
            let hungry = self.sound.timer_overflow(t);
            for (i, _) in hungry.into_iter().enumerate().filter(|h| h.1) {
                if let Some(channel) = self.queue_dma(i) {
                    self.run_dma(channel);
                }
            }
        }
        if let Some(next) = self.timers.get_mut(t + 1)
            && next.on()
            && next.cascades()
        {
            next.count += 1;
            if next.count > 0xffff {
                self.overflow(t + 1, due);
            }
        }
    }

    // ---- sound -----------------------------------------------------------

    fn sync_sound(&mut self, now: u64) {
        if now > self.sound_at {
            self.sound.run((now - self.sound_at) as u32);
            self.sound_at = now;
        }
    }

    pub(crate) fn reset_sound(&mut self) {
        self.sync_sound(self.now);
        self.sound.reset();
        self.plan_timers();
    }

    // ---- DMA -------------------------------------------------------------

    /// The channel that fills sound queue `i`.
    fn queue_dma(&self, i: usize) -> Option<usize> {
        (1..3).find(|&c| {
            self.reg(io::DMA0CNT_H + c as u32 * 12) & 0xb000 == 0xb000
                && self.dma[c].dst & 0x0fff_fffc == 0x0400_00a0 + i as u32 * 4
        })
    }

    /// Start the channels that wait for `kind`: 1 for VBlank, 2 for HBlank.
    fn trigger_dma(&mut self, kind: u16) {
        for channel in 0..4 {
            let control = self.reg(io::DMA0CNT_H + channel as u32 * 12);
            if control & 0x8000 != 0 && control >> 12 & 3 == kind {
                self.run_dma(channel);
            }
        }
    }

    fn dma_address(&self, off: u32, mask: u32) -> u32 {
        (u32::from(self.reg(off)) | u32::from(self.reg(off + 2)) << 16) & mask
    }

    fn dma_count(&self, channel: usize) -> u32 {
        let mask = if channel == 3 { 0xffff } else { 0x3fff };
        let n = u32::from(self.reg(io::DMA0CNT_L + channel as u32 * 12)) & mask;
        if n == 0 { mask + 1 } else { n }
    }

    fn write_dma_control(&mut self, channel: usize, value: u16) {
        let base = io::DMA0SAD + channel as u32 * 12;
        let at = (base + 10) as usize / 2;
        let was = self.io[at];
        self.io[at] = value & if channel == 3 { 0xffe0 } else { 0xf7e0 };
        if value & 0x8000 != 0 && was & 0x8000 == 0 {
            // Channel 0 cannot read the cartridge, and only 3 writes to it.
            self.dma[channel] = Dma {
                src: self.dma_address(base, if channel == 0 { 0x07ff_ffff } else { 0x0fff_ffff }),
                dst: self.dma_address(base + 4, if channel == 3 { 0x0fff_ffff } else { 0x07ff_ffff }),
                count: self.dma_count(channel),
            };
            if value & 0x3000 == 0 {
                self.run_dma(channel);
            }
        }
        // A sound queue may have won or lost its supply.
        self.plan_timers();
    }

    fn run_dma(&mut self, channel: usize) {
        let base = io::DMA0SAD + channel as u32 * 12;
        let control = self.reg(base + 10);
        let Dma { mut src, mut dst, mut count } = self.dma[channel];
        let queue = control & 0x3000 == 0x3000 && matches!(channel, 1 | 2);
        let word = queue || control & 0x400 != 0;
        count = if queue { 4 } else { count.max(1) };
        let size = if word { 4 } else { 2 };
        let step = |bits: u16| match bits & 3 {
            1 => 0u32.wrapping_sub(size),
            2 => 0,
            _ => size,
        };
        // The cartridge only counts up.
        let step_src = if matches!(src >> 24, 8..=13) { size } else { step(control >> 7) };
        let step_dst = if queue { 0 } else { step(control >> 5) };
        let (from, to) = (src as usize >> 24 & 15, dst as usize >> 24 & 15);
        let c = &self.costs;
        let (first, next) = if word { (&c.two, &c.next_two) } else { (&c.one, &c.next_one) };
        self.now += 2 + u64::from(first[from]) + u64::from(first[to])
            + u64::from(count - 1) * (u64::from(next[from]) + u64::from(next[to]));
        (self.ahead, self.follows) = (0, false);

        (src, dst) = (src & !(size - 1), dst & !(size - 1));
        for left in (1..=count).rev() {
            if word {
                let v = if src < 0x0200_0000 { self.latch } else { self.load32(src) };
                self.latch = v;
                self.store32(dst, v);
            } else if self.cart.at_eeprom(dst) {
                // One bit each; the chip tells address from data by how many
                // are still to come.
                let bit = self.load16(src);
                self.cart.eeprom_write_bit(bit, left, self.now);
            } else {
                let v = if src < 0x0200_0000 { self.latch as u16 } else { self.load16(src) };
                self.latch = u32::from(v) * 0x1_0001;
                self.store16(dst, v);
            }
            src = src.wrapping_add(step_src);
            dst = dst.wrapping_add(step_dst);
        }

        self.dma[channel].src = src;
        self.dma[channel].dst = dst;
        if control & 0x200 != 0 && control & 0x3000 != 0 {
            self.dma[channel].count = self.dma_count(channel);
            if control >> 5 & 3 == 3 && !queue {
                let mask = if channel == 3 { 0x0fff_ffff } else { 0x07ff_ffff };
                self.dma[channel].dst = self.dma_address(base + 4, mask);
            }
        } else {
            self.io[(base + 10) as usize / 2] &= !0x8000;
        }
        if control & 0x4000 != 0 {
            self.raise(irq::DMA0 << channel);
        }
    }

    // ---- registers -------------------------------------------------------

    fn read_io(&mut self, off: u32) -> u16 {
        match off {
            // Not the scroll, affine, window edge, mosaic and fade registers.
            0x000..=0x00e | 0x048 | 0x04a | 0x050 | 0x052 => self.reg(off),
            io::SOUND_BASE..0x0a0 => {
                self.sync_sound(self.now);
                u16::from_le_bytes([self.sound.read8(off), self.sound.read8(off + 1)])
            }
            0x0b8 | 0x0c4 | 0x0d0 | 0x0dc => 0,
            0x0ba | 0x0c6 | 0x0d2 | 0x0de => self.reg(off),
            0x100..0x110 => {
                let t = (off as usize - 0x100) / 4;
                if off & 2 != 0 {
                    self.timers[t].control
                } else {
                    self.settle_timers();
                    let mut timer = self.timers[t];
                    timer.catch_up(self.now);
                    timer.count as u16
                }
            }
            0x120..=0x12a | 0x130..=0x134 | 0x140 | 0x150..=0x158 | 0x200..=0x204 | 0x208 | 0x300 => self.reg(off),
            0x136 | 0x142 | 0x15a | 0x206 | 0x20a | 0x302 => 0,
            _ => (self.latch >> (8 * (off & 2))) as u16,
        }
    }

    fn write_io(&mut self, off: u32, value: u16) {
        let i = off as usize / 2;
        match off {
            io::DISPSTAT => {
                self.io[i] = self.io[i] & 7 | value & 0xff38;
                self.match_line();
            }
            io::VCOUNT | io::KEYINPUT => {}
            io::BG0CNT | io::BG1CNT => self.io[i] = value & 0xdfff,
            0x028..=0x02e | 0x038..=0x03e => {
                self.io[i] = value;
                self.ppu.latch(&self.io, (off as usize - 0x28) / 16, (off as usize / 4) & 1);
            }
            io::WININ | io::WINOUT => self.io[i] = value & 0x3f3f,
            io::BLDCNT => self.io[i] = value & 0x3fff,
            io::BLDALPHA => self.io[i] = value & 0x1f1f,
            io::SOUND_BASE..io::SOUND_END => {
                let [low, high] = value.to_le_bytes();
                self.write_sound(off, low);
                self.write_sound(off + 1, high);
            }
            0x0b0..0x0e0 if (off - 0x0b0) % 12 == 10 => {
                self.write_dma_control((off as usize - 0x0b0) / 12, value);
            }
            0x100..0x110 => {
                let t = (off as usize - 0x100) / 4;
                if off & 2 != 0 {
                    self.write_timer(t, value);
                } else {
                    // Used at the next start or overflow.
                    self.settle_timers();
                    self.timers[t].catch_up(self.now);
                    self.timers[t].reload = value;
                }
            }
            io::SIOCNT => {
                self.io[i] = value;
                // Bits 12-13: 8 or 32 bits (bit 0: this side sets the pace)
                // or several players, of whom this is the only one.
                if value & 0x80 != 0 && self.reg(io::RCNT) & 0x8000 == 0 {
                    let cycles = match value >> 12 & 3 {
                        0 if value & 1 != 0 => 8 * 64,
                        1 if value & 1 != 0 => 32 * 64,
                        2 => 4 * 18 * 145,
                        _ => return,
                    };
                    self.serial_due = self.now + cycles;
                    self.plan();
                }
            }
            io::KEYCNT => {
                self.io[i] = value & 0xc3ff;
                self.check_keys();
            }
            io::IE => {
                self.io[i] = value & 0x3fff;
                self.update_irq();
            }
            io::IF => {
                self.io[i] &= !value;
                self.update_irq();
            }
            io::WAITCNT => {
                self.io[i] = value & 0x5fff;
                self.set_waits();
            }
            io::IME => {
                self.io[i] = value & 1;
                self.update_irq();
            }
            io::POSTFLG => {
                self.io[i] |= value & 1;
                if self.code == 0 {
                    self.halt(value >> 15 != 0);
                }
            }
            _ => self.io[i] = value,
        }
    }

    fn write_io8(&mut self, off: u32, value: u8) {
        let half = off & !1;
        let shift = 8 * (off & 1);
        match half {
            io::SOUND_BASE..io::SOUND_END => self.write_sound(off, value),
            io::IF => self.write_io(half, u16::from(value) << shift),
            io::POSTFLG if off & 1 != 0 => self.halt(value & 0x80 != 0),
            io::POSTFLG => self.io[half as usize / 2] |= u16::from(value & 1),
            _ => {
                let old = match half {
                    0x100..0x110 if half & 2 != 0 => self.timers[(half as usize - 0x100) / 4].control,
                    0x100..0x110 => self.timers[(half as usize - 0x100) / 4].reload,
                    _ => self.reg(half),
                };
                self.write_io(half, old & !(0xff << shift) | u16::from(value) << shift);
            }
        }
    }

    fn write_sound(&mut self, off: u32, value: u8) {
        if off < 0x0a0 {
            self.sync_sound(self.now);
        }
        self.sound.write8(off, value);
        if matches!(off, 0x82..=0x84) {
            self.plan_timers();
        }
    }

    fn set_waits(&mut self) {
        self.costs = Costs::new(self.reg(io::WAITCNT));
        self.prefetch = self.reg(io::WAITCNT) & 0x4000 != 0;
        self.ahead = 0;
    }

    /// Stop the CPU until an interrupt; everything else too, if `stop`.
    pub(crate) fn halt(&mut self, stop: bool) {
        (self.halted, self.stopped) = (true, stop);
        self.attend();
    }

    // ---- memory, without the time it takes -------------------------------

    /// What the CPU reads where nothing answers.
    fn open_bus(&self, addr: u32) -> u32 {
        self.latch.rotate_right(8 * (addr & 3))
    }

    fn read_bios(&mut self, addr: u32) -> u32 {
        if addr >= 0x4000 {
            return self.latch;
        }
        // Only the BIOS itself can read the BIOS.
        if self.code == 0
            && let Some(b) = self.bios.get(addr as usize & !3..(addr as usize & !3) + 4)
        {
            return u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        }
        self.bios_latch
    }

    /// Past the end of the ROM the bus still holds the address.
    #[cold]
    fn past_rom(addr: u32) -> u16 {
        (addr >> 1) as u16
    }

    #[inline(always)]
    fn rom16(&self, addr: u32) -> u16 {
        match self.cart.rom.as_chunks::<2>().0.get((addr & 0x01ff_ffff) as usize / 2) {
            Some(&b) => u16::from_le_bytes(b),
            None => Self::past_rom(addr),
        }
    }

    #[inline(always)]
    fn rom32(&self, addr: u32) -> u32 {
        match self.cart.rom.as_chunks::<4>().0.get((addr & 0x01ff_ffff) as usize / 4) {
            Some(&b) => u32::from_le_bytes(b),
            None => u32::from(Self::past_rom(addr)) | u32::from(Self::past_rom(addr | 2)) << 16,
        }
    }

    fn load8(&mut self, addr: u32) -> u8 {
        match addr >> 24 {
            0x0e | 0x0f => self.cart.read8(addr),
            _ => (self.load16(addr & !1) >> (8 * (addr & 1))) as u8,
        }
    }

    fn load16(&mut self, addr: u32) -> u16 {
        match addr >> 24 {
            0x00 => (self.read_bios(addr) >> (8 * (addr & 2))) as u16,
            0x02 => get16(&self.ewram, addr as usize & 0x3fffe),
            0x03 => get16(&self.iwram, addr as usize & 0x7ffe),
            0x04 if addr & 0x00ff_fc00 == 0 => self.read_io(addr & 0x3fe),
            0x05 => get16(&self.palette, addr as usize & 0x3fe),
            0x06 => get16(&self.vram, vram_at(addr & !1)),
            0x07 => get16(&self.oam, addr as usize & 0x3fe),
            0x0d if self.cart.at_eeprom(addr) => self.cart.eeprom_read(self.now),
            0x08..=0x0d => self.rom16(addr),
            // Eight bits wide: the byte shows on both halves.
            0x0e | 0x0f => u16::from(self.cart.read8(addr)) * 0x101,
            _ => self.open_bus(addr & 2) as u16,
        }
    }

    fn load32(&mut self, addr: u32) -> u32 {
        match addr >> 24 {
            0x00 => self.read_bios(addr),
            0x02 => get32(&self.ewram, addr as usize & 0x3fffc),
            0x03 => get32(&self.iwram, addr as usize & 0x7ffc),
            0x05 => get32(&self.palette, addr as usize & 0x3fc),
            0x06 => get32(&self.vram, vram_at(addr & !3)),
            0x07 => get32(&self.oam, addr as usize & 0x3fc),
            0x08..=0x0c => self.rom32(addr),
            0x0e | 0x0f => u32::from(self.cart.read8(addr)) * 0x0101_0101,
            0x04 | 0x0d => u32::from(self.load16(addr & !3)) | u32::from(self.load16(addr & !3 | 2)) << 16,
            _ => self.latch,
        }
    }

    fn store8(&mut self, addr: u32, value: u8) {
        match addr >> 24 {
            0x02 => self.ewram[addr as usize & 0x3ffff] = value,
            0x03 => self.iwram[addr as usize & 0x7fff] = value,
            0x04 if addr & 0x00ff_fc00 == 0 => self.write_io8(addr & 0x3ff, value),
            // Video memory has no byte writes: palettes and backgrounds take
            // the byte twice, sprites and their tiles nothing.
            0x05 => put16(&mut self.palette, addr as usize & 0x3fe, u16::from(value) * 0x101),
            0x06 => {
                let at = vram_at(addr & !1);
                if at < if self.reg(io::DISPCNT) & 7 >= 3 { 0x14000 } else { 0x10000 } {
                    put16(&mut self.vram, at, u16::from(value) * 0x101);
                }
            }
            0x0e | 0x0f => self.cart.write8(addr, value),
            _ => {}
        }
    }

    fn store16(&mut self, addr: u32, value: u16) {
        match addr >> 24 {
            0x02 => put16(&mut self.ewram, addr as usize & 0x3fffe, value),
            0x03 => put16(&mut self.iwram, addr as usize & 0x7ffe, value),
            0x04 if addr & 0x00ff_fc00 == 0 => self.write_io(addr & 0x3fe, value),
            0x05 => put16(&mut self.palette, addr as usize & 0x3fe, value),
            0x06 => put16(&mut self.vram, vram_at(addr & !1), value),
            0x07 => put16(&mut self.oam, addr as usize & 0x3fe, value),
            0x08 => self.cart.write_rom(addr & !1, value),
            0x0e | 0x0f => self.cart.write8(addr, value.rotate_right((addr & 1) * 8) as u8),
            _ => {}
        }
    }

    fn store32(&mut self, addr: u32, value: u32) {
        match addr >> 24 {
            0x02 => put32(&mut self.ewram, addr as usize & 0x3fffc, value),
            0x03 => put32(&mut self.iwram, addr as usize & 0x7ffc, value),
            0x06 => put32(&mut self.vram, vram_at(addr & !3), value),
            0x0e | 0x0f => self.cart.write8(addr, value.rotate_right((addr & 3) * 8) as u8),
            _ => {
                self.store16(addr & !3, value as u16);
                self.store16(addr & !3 | 2, (value >> 16) as u16);
            }
        }
    }

    /// A fetch from anywhere but work RAM and the cartridge.
    #[inline(never)]
    fn fetch_elsewhere(&mut self, addr: u32, word: bool) -> u32 {
        let region = addr as usize >> 24 & 15;
        self.now += u64::from(if word { self.costs.two[region] } else { self.costs.one[region] });
        if addr < 0x4000 {
            if self.bios.is_empty() {
                return if addr == IRQ_RETURN { 0xef00_0000 | SWI_IRQ_RETURN << 16 } else { 0 };
            }
            self.bios_latch = self.read_bios(addr);
            return if word { self.bios_latch } else { self.bios_latch >> (8 * (addr & 2)) & 0xffff };
        }
        if word { self.load32(addr) } else { u32::from(self.load16(addr)) }
    }
}

impl ArmBus for GbaBus {
    #[inline(always)]
    fn fetch16(&mut self, addr: u32) -> u16 {
        let v = match addr >> 24 {
            0x08..=0x0d => {
                let region = addr as usize >> 24;
                self.spend_fetch(self.costs.one[region], self.costs.next_one[region]);
                self.rom16(addr)
            }
            0x03 => {
                self.now += 1;
                get16(&self.iwram, addr as usize & 0x7ffe)
            }
            _ => self.fetch_elsewhere(addr, false) as u16,
        };
        self.latch = u32::from(v) * 0x1_0001;
        v
    }
    #[inline(always)]
    fn fetch32(&mut self, addr: u32) -> u32 {
        let v = match addr >> 24 {
            0x03 => {
                self.now += 1;
                get32(&self.iwram, addr as usize & 0x7ffc)
            }
            0x08..=0x0d => {
                let region = addr as usize >> 24;
                self.spend_fetch(self.costs.two[region], self.costs.next_two[region]);
                self.rom32(addr)
            }
            _ => self.fetch_elsewhere(addr, true),
        };
        self.latch = v;
        v
    }
    #[inline]
    fn read8(&mut self, addr: u32) -> u8 {
        let region = addr as usize >> 24;
        match region {
            0x03 => {
                self.spend(1);
                self.iwram[addr as usize & 0x7fff]
            }
            0x02 => {
                self.spend(3);
                self.ewram[addr as usize & 0x3ffff]
            }
            0x08..=0x0c => {
                self.spend_rom(self.costs.one[region]);
                (self.rom16(addr) >> (8 * (addr & 1))) as u8
            }
            _ => {
                self.spend(self.costs.one[region & 15]);
                self.load8(addr)
            }
        }
    }
    #[inline]
    fn read16(&mut self, addr: u32) -> u16 {
        let region = addr as usize >> 24;
        match region {
            0x03 => {
                self.spend(1);
                get16(&self.iwram, addr as usize & 0x7ffe)
            }
            0x02 => {
                self.spend(3);
                get16(&self.ewram, addr as usize & 0x3fffe)
            }
            0x08..=0x0c => {
                self.spend_rom(self.costs.one[region]);
                self.rom16(addr)
            }
            _ => {
                self.spend(self.costs.one[region & 15]);
                self.load16(addr)
            }
        }
    }
    #[inline]
    fn read32(&mut self, addr: u32) -> u32 {
        let region = addr as usize >> 24;
        match region {
            0x03 => {
                self.spend(1);
                get32(&self.iwram, addr as usize & 0x7ffc)
            }
            0x02 => {
                self.spend(6);
                get32(&self.ewram, addr as usize & 0x3fffc)
            }
            0x08..=0x0c => {
                self.spend_rom(self.costs.two[region]);
                self.rom32(addr)
            }
            _ => {
                self.spend(self.costs.two[region & 15]);
                self.load32(addr)
            }
        }
    }
    #[inline]
    fn read32_next(&mut self, addr: u32) -> u32 {
        let region = addr as usize >> 24;
        if let 0x08..=0x0c = region {
            self.spend_rom(self.costs.next_two[region]);
            return self.rom32(addr);
        }
        self.read32(addr)
    }
    #[inline]
    fn write8(&mut self, addr: u32, value: u8) {
        let region = addr as usize >> 24;
        self.spend(self.costs.one[region & 15]);
        if region == 3 {
            self.iwram[addr as usize & 0x7fff] = value;
        } else {
            self.store8(addr, value);
        }
    }
    #[inline]
    fn write16(&mut self, addr: u32, value: u16) {
        let region = addr as usize >> 24;
        self.spend(self.costs.one[region & 15]);
        if region == 3 {
            put16(&mut self.iwram, addr as usize & 0x7ffe, value);
        } else {
            self.store16(addr, value);
        }
    }
    #[inline]
    fn write32(&mut self, addr: u32, value: u32) {
        let region = addr as usize >> 24;
        self.spend(self.costs.two[region & 15]);
        if region == 3 {
            put32(&mut self.iwram, addr as usize & 0x7ffc, value);
        } else {
            self.store32(addr, value);
        }
    }
    #[inline(always)]
    fn jump(&mut self, addr: u32) {
        self.code = (addr >> 24) as u8;
        (self.ahead, self.follows) = (0, false);
    }
    #[inline(always)]
    fn idle(&mut self, cycles: u32) {
        self.now += u64::from(cycles);
        if self.prefetch {
            self.ahead += cycles;
        }
    }
    fn swi(&mut self, comment: u32) -> bool {
        if self.has_bios() {
            return false;
        }
        // The number is in the top byte of an ARM call's 24 bits.
        self.pending_swi = Some(if comment > 0xff { comment >> 16 } else { comment });
        self.attend();
        true
    }
}

/// The GBA machine.
pub struct Gba {
    pub cpu: Arm7,
    pub bus: GbaBus,
    cheats: Vec<Code>,
}

impl Gba {
    pub fn new(cart: GbaCart) -> Self {
        Self::with_bios(cart, Vec::new())
    }

    /// With a real BIOS image (16 KiB) its own code runs.
    pub fn with_bios(cart: GbaCart, bios: Vec<u8>) -> Self {
        let mut m = Self { cpu: Arm7::new(), bus: GbaBus::new(cart, bios), cheats: Vec::new() };
        m.reset();
        m
    }

    /// Power on, as the BIOS hands over to the cartridge. The save chip keeps
    /// what it holds.
    pub fn reset(&mut self) {
        self.bus.reset();
        self.start_cpu(0x0800_0000);
    }

    /// The CPU as the BIOS starts a game: System mode, and a stack for each
    /// mode that needs one.
    pub(crate) fn start_cpu(&mut self, entry: u32) {
        self.cpu = Arm7::new();
        self.cpu.cpsr = arm7::MODE_SYS;
        self.cpu.r[13] = 0x0300_7f00;
        self.cpu.r[15] = entry;
        self.cpu.r_user = [0x0300_7f00, 0];
        self.cpu.r_svc = [0x0300_7fe0, 0];
        self.cpu.r_irq = [0x0300_7fa0, 0];
    }

    /// The line being shown (0-227, from 160 on in VBlank).
    pub fn vcount(&self) -> u16 {
        self.bus.reg(io::VCOUNT)
    }

    pub fn dispcnt(&self) -> u16 {
        self.bus.reg(io::DISPCNT)
    }

    pub fn frames_run(&self) -> u64 {
        self.bus.frames_run
    }

    // ---- running ---------------------------------------------------------

    /// Use these cheats and no others. They are not part of a save state.
    pub fn set_cheats(&mut self, codes: &[Code]) {
        self.cheats = codes.to_vec();
    }

    /// Put the cheats to work, before each frame.
    fn apply_cheats(&mut self) {
        // Memory only: nothing a game could notice but the value.
        fn ram(bus: &mut GbaBus, addr: u32) -> &mut u8 {
            match addr >> 24 {
                3 => &mut bus.iwram[addr as usize & 0x7fff],
                _ => &mut bus.ewram[addr as usize & 0x3ffff],
            }
        }
        let bus = &mut self.bus;
        let get = |bus: &mut GbaBus, addr: u32| u16::from_le_bytes([*ram(bus, addr), *ram(bus, addr | 1)]);
        let put = |bus: &mut GbaBus, addr: u32, bytes: &[u8]| {
            for (i, &b) in bytes.iter().enumerate() {
                *ram(bus, addr + i as u32) = b;
            }
        };
        let mut codes = self.cheats.iter().copied();
        while let Some(code) = codes.next() {
            match code {
                Code::Hold { addr, value, bytes } => put(bus, addr, &value.to_le_bytes()[..usize::from(bytes)]),
                Code::Row { addr, value, count, add, stride } => {
                    for i in 0..count {
                        let at = addr.wrapping_add(u32::from(i) * u32::from(stride));
                        put(bus, at & !1, &value.wrapping_add(i.wrapping_mul(add)).to_le_bytes());
                    }
                }
                Code::Breaker { kind: 3, addr, value } => put(bus, addr, &[value as u8]),
                Code::Breaker { kind, addr, value } => {
                    let addr = addr & !1;
                    let old = if kind == 0xd { bus.reg(io::KEYINPUT) } else { get(bus, addr) };
                    let holds = match kind {
                        2 | 6 | 8 | 0xe => {
                            let new = match kind {
                                2 => old | value,
                                6 => old & value,
                                8 => value,
                                _ => old.wrapping_add(value),
                            };
                            put(bus, addr, &new.to_le_bytes());
                            true
                        }
                        7 => old == value,
                        0xa => old != value,
                        0xb => old as i16 > value as i16,
                        0xc => (old as i16) < value as i16,
                        0xd => old & value == 0,
                        0xf => old & value != 0,
                        _ => true,
                    };
                    if !holds {
                        codes.next();
                    }
                }
                Code::Ram { .. } | Code::Rom { .. } => {}
            }
        }
    }

    /// Run to the start of the next VBlank.
    pub fn run_frame(&mut self) {
        self.apply_cheats();
        self.bus.frame_done = false;
        while !self.bus.frame_done {
            if self.ready() {
                // The CPU can neither see nor cause anything before `until`.
                while self.bus.now < self.bus.until {
                    self.cpu.step(&mut self.bus);
                }
            }
        }
        self.bus.sync_sound(self.bus.now);
        if let Some(clock) = &mut self.bus.cart.clock {
            clock.run(CYCLES_PER_FRAME);
        }
    }

    /// Run one instruction, or skip to the next event while halted.
    pub fn step(&mut self) {
        if self.ready() {
            self.cpu.step(&mut self.bus);
        }
        if let Some(call) = self.bus.pending_swi.take() {
            gba_bios::call(self, call);
        }
    }

    /// See to all that waits. Says whether the CPU can go on, up to `until`.
    fn ready(&mut self) -> bool {
        if let Some(call) = self.bus.pending_swi.take() {
            gba_bios::call(self, call);
        }
        let bus = &mut self.bus;
        bus.run_events();
        bus.until = bus.event;
        if bus.halted {
            if !bus.requested() {
                bus.now = bus.now.max(bus.event);
                return false;
            }
            (bus.halted, bus.stopped) = (false, false);
            bus.update_irq();
        }
        if bus.irq_line {
            if self.cpu.cpsr & arm7::I == 0 {
                self.interrupt();
            } else {
                // Taken as soon as the game allows it.
                self.bus.until = self.bus.now + 1;
            }
        }
        true
    }

    /// Take an interrupt.
    fn interrupt(&mut self) {
        self.cpu.irq();
        self.bus.until = self.bus.now + 1;
        if !self.bus.has_bios() {
            gba_bios::enter_interrupt(self);
        }
    }

    /// Append the sound made since the last call to `out`.
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        self.bus.sync_sound(self.bus.now);
        self.bus.sound.apu.drain_into(out);
    }

    /// Take the sound made since the last call: 44.1 kHz stereo.
    pub fn drain_samples(&mut self) -> Vec<i16> {
        let mut out = Vec::new();
        self.drain_into(&mut out);
        out
    }

    // ---- save states -----------------------------------------------------

    /// The whole machine between two frames, with its picture.
    pub fn save(&self) -> Vec<u8> {
        let mut w = Writer { bytes: self.snapshot_into(Vec::new()) };
        w.u32s(&self.bus.ppu.frame);
        w.bytes
    }

    /// The same without the picture, for rewind, into an old buffer.
    pub fn snapshot_into(&self, mut buffer: Vec<u8>) -> Vec<u8> {
        buffer.clear();
        let mut w = Writer { bytes: buffer };
        let b = &self.bus;
        w.bytes(STATE_MAGIC);
        w.u64(b.cart.rom_id);
        self.cpu.save(&mut w);
        for t in [b.now, b.line_due, b.serial_due, b.sound_at, b.frames_run] {
            w.u64(t);
        }
        for d in &b.dma {
            w.u32s(&[d.src, d.dst, d.count]);
        }
        for t in &b.timers {
            w.u16s(&[t.reload, t.control]);
            w.u32(t.count);
            w.u64(t.since);
        }
        w.u32s(&[b.ahead, b.latch, b.bios_latch, b.wait_pc]);
        w.u16(b.wait);
        w.u8(b.code);
        for flag in [b.hblank, b.follows, b.halted, b.stopped] {
            w.bool(flag);
        }
        w.u16s(&b.io[..]);
        b.ppu.save(&mut w);
        b.sound.save(&mut w);
        for m in [&b.iwram[..], &b.ewram[..], &b.vram[..], &b.palette[..], &b.oam[..]] {
            w.bytes(m);
        }
        b.cart.save(&mut w);
        w.bytes
    }

    /// Take back what [`Self::save`] or [`Self::snapshot_into`] gave. After an
    /// error the machine is only good for another load or a reset.
    pub fn load(&mut self, data: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(data);
        let magic = r.bytes(9)?;
        if magic != STATE_MAGIC {
            return Err(if magic.starts_with(b"EZGBAST") {
                "this save state is from another version of ezgb".into()
            } else {
                "not an ezgb save state for the Game Boy Advance".into()
            });
        }
        let b = &mut self.bus;
        if r.u64()? != b.cart.rom_id {
            return Err("this save state belongs to another game".into());
        }
        self.cpu.load(&mut r)?;
        for t in [&mut b.now, &mut b.line_due, &mut b.serial_due, &mut b.sound_at, &mut b.frames_run] {
            *t = r.u64()?;
        }
        // Everything due must lie close by, or the machine would never get there.
        let near = |t: u64| t <= b.now.saturating_add(1 << 24);
        if !near(b.line_due) || b.serial_due != NEVER && !near(b.serial_due) || b.sound_at > b.now {
            return Err("this save state is damaged".into());
        }
        for d in &mut b.dma {
            *d = Dma { src: r.u32()?, dst: r.u32()?, count: r.u32()?.min(0x10000) };
        }
        for t in &mut b.timers {
            *t = Timer { reload: r.u16()?, control: r.u16()?, count: r.u32()? & 0xffff, since: r.u64()?.min(b.now) };
        }
        for v in [&mut b.ahead, &mut b.latch, &mut b.bios_latch, &mut b.wait_pc] {
            *v = r.u32()?;
        }
        b.wait = r.u16()?;
        b.code = r.u8()?;
        for flag in [&mut b.hblank, &mut b.follows, &mut b.halted, &mut b.stopped] {
            *flag = r.bool()?;
        }
        let ahead = b.ahead;
        for v in b.io.iter_mut() {
            *v = r.u16()?;
        }
        b.io[io::VCOUNT as usize / 2] %= LINES_PER_FRAME;
        b.ppu.load(&mut r)?;
        b.sound.load(&mut r)?;
        for m in [&mut b.iwram[..], &mut b.ewram[..], &mut b.vram[..], &mut b.palette[..], &mut b.oam[..]] {
            let len = m.len();
            m.copy_from_slice(r.bytes(len)?);
        }
        b.cart.load(&mut r)?;
        if r.at_end() {
            b.ppu.frame.fill(0); // the next frame draws it
        } else {
            for px in &mut b.ppu.frame {
                *px = r.u32()?;
            }
        }
        r.finish()?;
        b.pending_swi = None;
        b.set_waits();
        b.ahead = ahead;
        b.await_timers();
        b.update_irq();
        b.until = 0;
        Ok(())
    }

    // ---- outside world ---------------------------------------------------

    pub fn frame(&self) -> &[u32] {
        &self.bus.ppu.frame
    }

    /// Hold exactly the [`key`]s in `pad`. KEYINPUT reads 0 for them.
    pub fn set_buttons(&mut self, pad: u16) {
        let now = !pad & 0x3ff;
        if self.bus.reg(io::KEYINPUT) != now {
            self.bus.io[io::KEYINPUT as usize / 2] = now;
            self.bus.check_keys();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `b .`: an endless loop.
    const LOOP: u32 = 0xeaff_fffe;

    /// A cartridge with a few ARM instructions.
    fn gba_with(words: &[u32]) -> Gba {
        let mut rom: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        rom.resize(0x400, 0);
        Gba::new(GbaCart::from_image(&rom).unwrap())
    }

    fn gba() -> Gba {
        gba_with(&[LOOP])
    }

    fn set(gba: &mut Gba, reg: u32, value: u16) {
        gba.bus.write16(0x0400_0000 + reg, value);
    }

    #[test]
    fn a_short_file_is_refused() {
        assert!(GbaCart::from_image(&[0; 0x80]).is_err());
    }

    #[test]
    fn a_frame_takes_its_time() {
        // Asleep or awake, and whether or not anything is drawn.
        for program in [&[LOOP][..], &[0xef02_0000, 0xeaff_fffd]] {
            let mut m = gba_with(program);
            m.run_frame();
            let start = m.bus.now;
            for _ in 0..5 {
                m.run_frame();
            }
            assert!((m.bus.now - start).abs_diff(5 * u64::from(CYCLES_PER_FRAME)) < 100);
            assert_eq!((m.vcount(), m.frames_run()), (160, 6));
        }
    }

    #[test]
    fn the_cartridge_is_slower_than_work_ram() {
        let mut m = gba();
        let start = m.bus.now;
        m.cpu.step(&mut m.bus); // fills the queue: a jump and two words more
        assert_eq!(m.bus.now - start, 8 + 6 + 6);
        // WAITCNT: 3 and 1 waits for the first cartridge window, read ahead.
        set(&mut m, io::WAITCNT, 0x4014);
        let start = m.bus.now;
        m.cpu.step(&mut m.bus);
        assert_eq!(m.bus.now - start, 6 + 4 + 4);
        m.bus.write32(0x0300_0000, LOOP);
        m.cpu.r[15] = 0x0300_0000;
        m.cpu.pipe_valid = false;
        let start = m.bus.now;
        m.cpu.step(&mut m.bus);
        assert_eq!(m.bus.now - start, 3);
    }

    #[test]
    fn an_interrupt_runs_the_handler_and_returns() {
        let mut m = gba();
        // mov r3, #0x42; mov r1, #0x03000000; str r3, [r1, #0x20]; then
        // acknowledge: mov r2, #1; ldr r1, =0x04000202; strh r2, [r1]; bx lr
        let handler = [
            0xe3a0_3042, 0xe3a0_1403, 0xe581_3020, 0xe3a0_2001, 0xe59f_1004, 0xe1c1_20b0, 0xe12f_ff1e, 0x0400_0202,
        ];
        for (i, v) in handler.into_iter().enumerate() {
            m.bus.write32(0x0300_0000 + 4 * i as u32, v);
        }
        m.bus.write32(0x0300_7ffc, 0x0300_0000);
        set(&mut m, io::DISPSTAT, 8);
        set(&mut m, io::IE, irq::VBLANK);
        set(&mut m, io::IME, 1);
        m.cpu.r[1] = 77;
        let before = m.cpu.r[13];
        m.run_frame();
        for _ in 0..40 {
            m.step();
        }
        assert_eq!(m.bus.read32(0x0300_0020), 0x42, "the handler ran");
        assert_eq!((m.cpu.mode(), m.cpu.r[1], m.cpu.r[13]), (arm7::MODE_SYS, 77, before));
        assert_eq!(m.cpu.r[15], 0x0800_0000, "back in the loop");
    }

    /// A handler that acknowledges and tells the BIOS, and a program that
    /// waits for VBlank and counts in r4.
    fn waiting(wait: u32) -> Gba {
        // swi wait; add r4, r4, #1; b back
        let mut m = gba_with(&[wait, 0xe284_4001, 0xeaff_fffc]);
        // r0 is 0x04000000: ldr r1, [r0, #0x200]!; and r1, r1, r1, lsr #16;
        // strh r1, [r0, #2]; ldrh r2, [r0, #-0x208]; the flags are below
        // 0x04000000 as well: mov r0, #0x04000000; ldrh r2, [r0, #-8];
        // orr r2, r2, r1; strh r2, [r0, #-8]; bx lr
        let handler = [
            0xe5b0_1200, 0xe001_1821, 0xe1c0_10b2, 0xe3a0_0301, 0xe150_20b8, 0xe182_2001, 0xe140_20b8, 0xe12f_ff1e,
        ];
        for (i, v) in handler.into_iter().enumerate() {
            m.bus.write32(0x0300_0000 + 4 * i as u32, v);
        }
        m.bus.write32(0x0300_7ffc, 0x0300_0000);
        m
    }

    #[test]
    fn a_wait_for_vblank_sleeps_through_other_interrupts() {
        let mut m = waiting(0xef05_0000);
        set(&mut m, io::DISPSTAT, 0x18); // VBlank and HBlank
        set(&mut m, io::IE, irq::VBLANK | irq::HBLANK);
        set(&mut m, io::IME, 1);
        for _ in 0..10 {
            m.run_frame();
        }
        assert!((9..=10).contains(&m.cpu.r[4]), "{} frames counted", m.cpu.r[4]);
    }

    #[test]
    fn halt_ends_without_the_master_switch() {
        let mut m = gba_with(&[0xef02_0000, 0xe284_4001, 0xeaff_fffc]);
        set(&mut m, io::DISPSTAT, 8);
        set(&mut m, io::IE, irq::VBLANK);
        m.run_frame();
        for _ in 0..4 {
            m.step();
        }
        assert!(m.cpu.r[4] > 0);
    }

    #[test]
    fn a_key_raises_its_interrupt() {
        let mut m = gba();
        set(&mut m, io::KEYCNT, 0x4000 | key::START | key::A);
        m.set_buttons(key::B);
        assert_eq!(m.bus.read16(0x0400_0202), 0);
        m.set_buttons(key::A);
        assert_eq!(m.bus.read16(0x0400_0202), irq::KEYPAD);
        assert_eq!(m.bus.read16(0x0400_0130), 0x3fe);
    }

    #[test]
    fn blanking_flags_come_and_go() {
        let mut m = gba();
        set(&mut m, io::DISPSTAT, 100 << 8);
        let mut seen = [0u32; 3];
        let (mut last, mut lines) = (0, 0);
        let end = m.bus.now + u64::from(CYCLES_PER_FRAME);
        while m.bus.now < end {
            m.step();
            let stat = m.bus.reg(io::DISPSTAT);
            if stat != last {
                for (i, n) in seen.iter_mut().enumerate() {
                    *n += u32::from(stat & !last & 1 << i != 0);
                }
                last = stat;
            }
            lines = lines.max(m.vcount());
        }
        assert_eq!((seen, lines), ([1, 228, 1], 227));
    }

    #[test]
    fn memory_repeats() {
        let mut m = gba();
        m.bus.write32(0x0200_0000, 0x1234_5678);
        assert_eq!(m.bus.read32(0x0204_0000), 0x1234_5678);
        m.bus.write32(0x0300_0000, 0xdead_beef);
        assert_eq!(m.bus.read32(0x0300_8000), 0xdead_beef);
        m.bus.write16(0x0500_0010, 0x1234);
        assert_eq!(m.bus.read16(0x0500_0410), 0x1234);
        m.bus.write16(0x0601_0000, 0x4321);
        assert_eq!(m.bus.read16(0x0601_8000), 0x4321);
        // Registers show in one place only, some not at all.
        set(&mut m, io::DISPCNT, 0x0403);
        assert_eq!(m.bus.read16(0x0400_0000), 0x0403);
        m.bus.latch = 0xabcd_1234;
        assert_eq!(m.bus.read16(0x0400_0010), 0x1234);
        assert_eq!(m.bus.read16(0x0400_0400), 0x1234);
    }

    #[test]
    fn byte_writes_to_registers_touch_one_byte() {
        let mut m = gba();
        set(&mut m, io::IE, 0x1234);
        m.bus.write8(0x0400_0200, 0x56);
        assert_eq!(m.bus.read16(0x0400_0200), 0x1256);
        m.bus.raise(irq::VBLANK | irq::DMA0);
        m.bus.write8(0x0400_0202, 0xff);
        assert_eq!(m.bus.read16(0x0400_0202), irq::DMA0);
    }

    // ---- states ----------------------------------------------------------

    #[test]
    fn a_state_carries_on_exactly() {
        let mut m = waiting(0xef05_0000);
        set(&mut m, io::DISPSTAT, 0x18);
        set(&mut m, io::IE, 0xffff);
        set(&mut m, io::IME, 1);
        set(&mut m, 0x84, 0x80);
        set(&mut m, 0x80, 0xff77);
        set(&mut m, 0x82, 0x0b06);
        set(&mut m, 0x62, 0xf080);
        set(&mut m, 0x64, 0x8700);
        set(&mut m, 0x100, 0xfe00);
        set(&mut m, 0x102, 0xc0);
        set(&mut m, 0x106, 0xc4);
        for _ in 0..5 {
            m.run_frame();
        }
        let state = m.save();
        assert!(m.snapshot_into(vec![1; 9]) == state[..state.len() - 4 * SCREEN_W * SCREEN_H]);
        let mut other = waiting(0xef05_0000);
        other.load(&state).unwrap();
        assert!(other.save() == state);
        for _ in 0..5 {
            m.run_frame();
            other.run_frame();
        }
        assert!(m.save() == other.save());
        let mut another = gba();
        assert!(another.load(&state).unwrap_err().contains("another game"));
        assert!(other.load(&state[..state.len() - 1]).is_err());
    }

    // ---- sound, timers ---------------------------------------------------

    #[test]
    fn sound_plays_through_the_machine() {
        let mut m = gba();
        for (reg, v) in [(0x84, 0x80), (0x80, 0xff77), (0x82, 2), (0x62, 0xf080), (0x64, 0x86d6)] {
            set(&mut m, reg, v);
        }
        for _ in 0..20 {
            m.run_frame();
        }
        let samples = m.drain_samples();
        // 20 frames less the end of the first, at 59.7 a second.
        assert!((28_500..29_600).contains(&samples.len()), "{}", samples.len());
        assert!(samples.iter().any(|&x| x > 1000), "silent");
        assert!(m.drain_samples().is_empty());
    }

    #[test]
    fn a_timer_empties_the_sound_queue_and_dma_fills_it() {
        let mut m = gba();
        for i in 0..0x4000 {
            m.bus.ewram[i] = if i / 16 % 2 == 0 { 100 } else { 156 }; // 100, -100
        }
        set(&mut m, 0x84, 0x80);
        set(&mut m, 0x82, 0x0b04); // queue A, full, both sides, timer 0
        set_up_dma(&mut m, 1, 0x0200_0000, 0x0400_00a0, 0, 0xb600);
        set(&mut m, 0x100, 0x10000u32.wrapping_sub(512) as u16);
        set(&mut m, 0x102, 0x80);
        for _ in 0..3 {
            m.run_frame();
        }
        let left: Vec<i16> = m.drain_samples().into_iter().step_by(2).collect();
        let swings = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        // 32768 samples a second, 32 to a wave, for 1024 a second.
        let want = 1024.0 * left.len() as f64 / 44100.0;
        assert!((swings as f64 - want).abs() < 3.0, "{swings} waves, not {want}");
        assert!(m.bus.dma[1].src > 0x0200_0000 + 32768 / 25);
    }

    #[test]
    fn timers_count_time_and_each_other() {
        let mut m = gba();
        set(&mut m, 0x100, 0xff00);
        set(&mut m, 0x102, 0x80);
        set(&mut m, 0x106, 0xc4); // counts timer 0's overflows
        set(&mut m, 0x108, 0);
        let start = m.bus.now;
        set(&mut m, 0x10a, 0x81); // every 64 cycles
        while m.bus.now < start + 100_000 {
            m.step();
        }
        let time = m.bus.now - start;
        let read = |m: &mut Gba, r: u32| u64::from(m.bus.load16(0x0400_0000 + r));
        assert_eq!(read(&mut m, 0x108), time / 64);
        assert!(read(&mut m, 0x104).abs_diff(time / 256) <= 1);
        assert!(read(&mut m, 0x100) >= 0xff00);
        assert_eq!(m.bus.reg(io::IF), 0);
        // A counted overflow raises the interrupt too.
        set(&mut m, 0x106, 0);
        set(&mut m, 0x104, 0xfffe);
        set(&mut m, 0x106, 0xc4);
        for _ in 0..200 {
            m.step();
        }
        assert_eq!(m.bus.reg(io::IF), irq::TIMER1);
    }

    // ---- DMA -------------------------------------------------------------

    fn set_up_dma(m: &mut Gba, channel: u32, src: u32, dst: u32, n: u16, control: u16) {
        let base = 0x0400_00b0 + channel * 12;
        m.bus.write32(base, src);
        m.bus.write32(base + 4, dst);
        m.bus.write16(base + 8, n);
        m.bus.write16(base + 10, control);
    }

    #[test]
    fn dma_copies_at_once() {
        let mut m = gba();
        for i in 0..4u32 {
            m.bus.write32(0x0200_0000 + i * 4, 0x1111_0000 + i);
        }
        set_up_dma(&mut m, 0, 0x0200_0000, 0x0300_0000, 4, 0x8400);
        for i in 0..4u32 {
            assert_eq!(m.bus.read32(0x0300_0000 + i * 4), 0x1111_0000 + i);
        }
        assert_eq!(m.bus.read16(0x0400_00ba) & 0x8000, 0, "over");
        // Halfwords to one place: the last one stays.
        set_up_dma(&mut m, 3, 0x0200_0004, 0x0300_0100, 2, 0x8040);
        assert_eq!(m.bus.read32(0x0300_0100), 0x1111);
    }

    #[test]
    fn dma_counts_further_than_1024() {
        let mut m = gba();
        m.bus.ewram[..0x4000].fill(7);
        set_up_dma(&mut m, 3, 0x0200_0000, 0x0201_0000, 0x1000, 0x8400);
        assert!(m.bus.ewram[0x1_0000..0x1_4000].iter().all(|&b| b == 7));
        // A count of 0 is the most there is: 0x4000 words.
        set_up_dma(&mut m, 0, 0x0200_0000, 0x0202_0000, 0, 0x8500);
        assert!(m.bus.ewram[0x2_0000..0x3_0000].iter().all(|&b| b == 7));
    }

    #[test]
    fn dma_waits_for_vblank_and_comes_again() {
        let mut m = gba();
        m.bus.write32(0x0200_0000, 0xaa);
        m.bus.write32(0x0200_0004, 0xbb);
        set_up_dma(&mut m, 0, 0x0200_0000, 0x0300_0000, 1, 0xd660); // DAD reloads
        assert_eq!(m.bus.read32(0x0300_0000), 0);
        m.run_frame();
        assert_eq!(m.bus.read32(0x0300_0000), 0xaa);
        assert_eq!(m.bus.reg(io::IF), irq::DMA0);
        m.run_frame();
        assert_eq!(m.bus.read32(0x0300_0000), 0xbb);
        assert_eq!(m.bus.read16(0x0400_00ba) & 0x8000, 0x8000);
    }

    #[test]
    fn hblank_dma_runs_on_visible_lines_only() {
        let mut m = gba();
        set_up_dma(&mut m, 0, 0x0200_0000, 0x0300_0000, 1, 0xa600);
        m.run_frame();
        assert_eq!(m.bus.dma[0].src, 0x0200_0000 + 160 * 4);
        m.run_frame();
        assert_eq!(m.bus.dma[0].src, 0x0200_0000 + 320 * 4);
    }

    // ---- picture ---------------------------------------------------------

    const RED: u16 = 0x001f;
    const GREEN: u16 = 0x03e0;
    const BLUE: u16 = 0x7c00;

    fn colour(m: &mut Gba, i: usize, c: u16) {
        put16(&mut m.bus.palette, i * 2, c);
    }

    /// Background `bg` full of `tile` from palette bank `bank`.
    fn fill_map(m: &mut Gba, bg: usize, tile: u16, bank: u16) {
        for i in 0..0x400 {
            put16(&mut m.bus.vram, (16 + bg) * 0x800 + i * 2, bank << 12 | tile);
        }
        set(m, io::BG0CNT + bg as u32 * 2, (16 + bg as u16) << 8);
    }

    /// The dots of a line, drawn by a frame.
    fn line(m: &mut Gba, y: usize) -> Vec<u32> {
        m.run_frame();
        m.run_frame();
        m.frame()[y * SCREEN_W..][..SCREEN_W].to_vec()
    }

    #[test]
    fn text_uses_the_maps_palette_and_colour_0_is_clear() {
        let mut m = gba();
        colour(&mut m, 0, BLUE);
        colour(&mut m, 0x30, GREEN); // colour 0 of the bank never shows
        colour(&mut m, 0x31, RED);
        m.bus.vram[32..64].fill(0x01); // red on the even dots
        fill_map(&mut m, 0, 1, 3);
        set(&mut m, io::BG0HOFS, 1);
        set(&mut m, io::DISPCNT, 0x100);
        let got = line(&mut m, 5);
        assert_eq!(got[..3], [0xff, 0xff_0000, 0xff]);
        assert_eq!(got[238..], [0xff, 0xff_0000]);
    }

    /// Eight different colours from the left, in 16 or 256 colours, flipped or
    /// not both ways.
    #[test]
    fn tiles_flip_in_both_depths() {
        let mut m = gba();
        for c in 1..=8 {
            colour(&mut m, c, c as u16);
            colour(&mut m, 256 + c, c as u16);
        }
        // Only the second line of the tiles has dots.
        let (shallow, deep) = ([0x21, 0x43, 0x65, 0x87], [1, 2, 3, 4, 5, 6, 7, 8]);
        for side in [0, 0x1_0000] {
            m.bus.vram[side + 512 * 32 + 4..][..4].copy_from_slice(&shallow);
            m.bus.vram[side + 514 * 32 + 8..][..8].copy_from_slice(&deep);
        }
        for i in 0..128 {
            sprite(&mut m, i, [0x200, 0, 0]);
        }
        let ahead: Vec<u32> = (1..=8).map(|c| (c << 3 | c >> 2) << 16).collect();
        let back: Vec<u32> = ahead.iter().rev().copied().collect();
        for is_deep in [false, true] {
            for (flip, y) in [(0, 1), (1, 1), (2, 6), (3, 6)] {
                let expected = if flip & 1 == 0 { &ahead } else { &back };
                let at = format!("256 colours {is_deep}, flip {flip}");
                // Tiles of 256 colours are counted in twos.
                let tile = if is_deep { 257 } else { 512 };
                fill_map(&mut m, 0, tile | flip << 10, 0);
                let map = m.bus.io[io::BG0CNT as usize / 2];
                set(&mut m, io::BG0CNT, map | u16::from(is_deep) << 7);
                set(&mut m, io::DISPCNT, 0x140);
                let got = line(&mut m, y);
                assert_eq!((&got[..8], &got[232..]), (&expected[..], &expected[..]), "{at}");
                assert_eq!(line(&mut m, 7 - y)[..8], [0; 8], "{at}");

                let depth = u16::from(is_deep) << 13;
                sprite(&mut m, 0, [depth, flip << 12 | 40, if is_deep { 514 } else { 512 }]);
                set(&mut m, io::DISPCNT, 0x1040);
                assert_eq!(line(&mut m, y)[40..48], expected[..], "sprite, {at}");
                assert_eq!(line(&mut m, 7 - y)[40..48], [0; 8], "sprite, {at}");
                sprite(&mut m, 0, [0x200, 0, 0]);
            }
        }
    }

    #[test]
    fn windows_choose_layers() {
        let mut m = gba();
        colour(&mut m, 0, GREEN);
        colour(&mut m, 1, RED);
        m.bus.vram[32..64].fill(0x11);
        fill_map(&mut m, 0, 1, 0);
        set(&mut m, io::WIN0H, 16);
        set(&mut m, io::WIN0V, 160);
        set(&mut m, io::WININ, 1);
        set(&mut m, io::DISPCNT, 0x2100);
        let got = line(&mut m, 0);
        assert_eq!((got[15], got[16]), (0xff_0000, 0xff00));
        // A left edge past the right one wraps around.
        set(&mut m, io::WIN0H, 200 << 8 | 16);
        let got = line(&mut m, 0);
        assert_eq!((got[15], got[16], got[199], got[200]), (0xff_0000, 0xff00, 0xff00, 0xff_0000));
    }

    #[test]
    fn effects_blend_brighten_and_darken() {
        let mut m = gba();
        colour(&mut m, 1, RED);
        colour(&mut m, 2, BLUE);
        m.bus.vram[32..64].fill(0x11);
        m.bus.vram[64..96].fill(0x22);
        fill_map(&mut m, 0, 1, 0);
        fill_map(&mut m, 1, 2, 0);
        set(&mut m, io::BLDCNT, 0x0241);
        set(&mut m, io::BLDALPHA, 0x0808);
        set(&mut m, io::BLDY, 8);
        set(&mut m, io::DISPCNT, 0x300);
        assert_eq!(line(&mut m, 0)[0], 0x7b_007b);
        set(&mut m, io::BLDCNT, 0x81);
        assert_eq!(line(&mut m, 0)[0], 0xff_7b7b);
        set(&mut m, io::BLDCNT, 0xc1);
        assert_eq!(line(&mut m, 0)[0], 0x84_0000);
    }

    #[test]
    fn mosaic_repeats_the_first_dot() {
        let mut m = gba();
        colour(&mut m, 1, RED);
        colour(&mut m, 2, BLUE);
        m.bus.vram[32..64].fill(0x21); // red, blue, red, blue
        fill_map(&mut m, 0, 1, 0);
        m.bus.io[io::BG0CNT as usize / 2] |= 0x40;
        set(&mut m, io::MOSAIC, 2);
        set(&mut m, io::DISPCNT, 0x100);
        assert_eq!(line(&mut m, 0)[..6], [0xff_0000, 0xff_0000, 0xff_0000, 0xff, 0xff, 0xff]);
    }

    #[test]
    fn a_turned_background_has_byte_maps_of_256_colours() {
        let mut m = gba();
        colour(&mut m, 200, RED);
        colour(&mut m, 0, BLUE);
        // 16 x 16 tiles at 0x8000; the second of the second row is tile 3.
        m.bus.vram[0x8000 + 16 + 1] = 3;
        m.bus.vram[3 * 64..4 * 64].fill(200);
        set(&mut m, io::BG2CNT, 16 << 8);
        set(&mut m, io::DISPCNT, 0x401);
        let got = line(&mut m, 8);
        assert_eq!((got[7], got[8], got[15], got[16]), (0xff, 0xff_0000, 0xff_0000, 0xff));
        assert_eq!(line(&mut m, 7)[8], 0xff);
        // Twice as big, moved down 8 lines: PA and PD are a half.
        set(&mut m, io::BG2PA, 0x80);
        set(&mut m, io::BG2PA + 6, 0x80);
        m.bus.write32(0x0400_002c, (-4i32 * 256) as u32);
        let got = line(&mut m, 24);
        assert_eq!((got[15], got[16], got[31], got[32]), (0xff, 0xff_0000, 0xff_0000, 0xff));
        assert_eq!((line(&mut m, 23)[16], line(&mut m, 40)[16]), (0xff, 0xff));
    }

    #[test]
    fn bitmaps_turn_too() {
        let mut m = gba();
        set(&mut m, io::DISPCNT, 0x403);
        put16(&mut m.bus.vram, (10 * 240 + 20) * 2, GREEN);
        assert_eq!(line(&mut m, 10)[20], 0xff00);
        m.bus.write32(0x0400_0028, 5 << 8);
        assert_eq!(line(&mut m, 10)[15], 0xff00);
    }

    /// Sprite `i` with the three attributes `a`.
    fn sprite(m: &mut Gba, i: usize, a: [u16; 3]) {
        for (j, v) in a.into_iter().enumerate() {
            put16(&mut m.bus.oam, i * 8 + j * 2, v);
        }
    }

    fn sprites() -> Gba {
        let mut m = gba();
        for i in 0..128 {
            sprite(&mut m, i, [0x200, 0, 0]);
        }
        colour(&mut m, 256 + 1, RED);
        colour(&mut m, 256 + 2, GREEN);
        m.bus.vram[0x1_0000 + 512 * 32..][..32].fill(0x11);
        m.bus.vram[0x1_0000 + 513 * 32..][..32].fill(0x22);
        set(&mut m, io::DISPCNT, 0x1040);
        m
    }

    #[test]
    fn sprites_show_in_order_and_flip() {
        let mut m = sprites();
        sprite(&mut m, 3, [0x4000 | 20, 30, 512]); // 16 x 8: red, green
        sprite(&mut m, 4, [20, 34, 513]); // behind it
        let got = line(&mut m, 20);
        assert_eq!((got[29], got[30], got[37], got[38], got[46]), (0, 0xff_0000, 0xff_0000, 0xff00, 0));
        assert_eq!((line(&mut m, 19)[30], line(&mut m, 28)[30]), (0, 0));
        sprite(&mut m, 3, [0x4000 | 20, 0x1000 | 30, 512]);
        assert_eq!(line(&mut m, 20)[30], 0xff00);
        // They show over a bitmap as well.
        set(&mut m, io::DISPCNT, 0x1443);
        assert_eq!(line(&mut m, 20)[30], 0xff00);
        // Half off the left and top edges.
        sprite(&mut m, 3, [0x4000 | 252, 0x1ff & 0u16.wrapping_sub(8), 512]);
        let got = line(&mut m, 3);
        assert_eq!((got[0], got[8]), (0xff00, 0));
    }

    #[test]
    fn sprites_turn() {
        let mut m = sprites();
        // Sprite 16 x 8 turned a quarter in a box of twice the size, by the
        // second set of numbers.
        sprite(&mut m, 0, [0x4300 | 20, 1 << 9 | 30, 512]);
        for (at, v) in [(6, 0i16), (14, 0x100), (22, -0x100), (30, 0)] {
            put16(&mut m.bus.oam, 32 + at, v as u16);
        }
        // Its middle is (46, 28): the red half is above it, 8 dots wide.
        let up = line(&mut m, 22);
        assert_eq!((up[42], up[43], up[46], up[50], up[51]), (0, 0xff_0000, 0xff_0000, 0xff_0000, 0));
        assert_eq!(line(&mut m, 34)[45], 0xff00);
        assert_eq!(line(&mut m, 19)[45], 0);
    }

    #[test]
    fn ghosts_and_sprite_windows() {
        let mut m = sprites();
        colour(&mut m, 1, BLUE);
        m.bus.vram[32..64].fill(0x11);
        fill_map(&mut m, 0, 1, 0);
        m.bus.io[io::BG0CNT as usize / 2] |= 3;
        set(&mut m, io::DISPCNT, 0x1140);
        set(&mut m, io::BLDCNT, 0x100); // only what may be under
        set(&mut m, io::BLDALPHA, 0x0808);
        sprite(&mut m, 0, [0x400 | 20, 30, 512]);
        assert_eq!(line(&mut m, 20)[30], 0x7b_007b);
        // As a window it hides the background around it.
        sprite(&mut m, 0, [0x800 | 20, 30, 512]);
        set(&mut m, io::WINOUT, 0x0100);
        set(&mut m, io::DISPCNT, 0x9140);
        let got = line(&mut m, 20);
        assert_eq!((got[29], got[30], got[37], got[38]), (0, 0xff, 0xff, 0));
    }

    // ---- save chips ------------------------------------------------------

    fn cart_with(name: &[u8]) -> Gba {
        let mut rom = vec![0u8; 0x200];
        rom[0x100..0x100 + name.len()].copy_from_slice(name);
        Gba::new(GbaCart::from_image(&rom).unwrap())
    }

    /// The writes that go before each command of a flash chip.
    fn flash(m: &mut Gba, command: u8) {
        for (addr, v) in [(0x5555, 0xaa), (0x2aaa, 0x55), (0x5555, command)] {
            m.bus.write8(0x0e00_0000 + addr, v);
        }
    }

    #[test]
    fn a_clock_in_the_cartridge_shows_in_the_rom() {
        let mut m = cart_with(b"SIIRTC_V001");
        m.bus.cart.rom[0xc4..0xca].fill(0x5a);
        let mut m = Gba::new(GbaCart::from_image(&m.bus.cart.rom).unwrap());
        let registers = |m: &mut Gba| [0, 2, 4].map(|i| m.bus.read16(0x0800_00c4 + i));
        assert_eq!(registers(&mut m), [0x5a5a; 3], "ROM until the game asks");
        m.bus.write16(0x0800_00c8, 1);
        m.bus.write32(0x0800_00c4, 0x0007_0000);
        m.bus.write16(0x0800_00c4, 5);
        assert_eq!(registers(&mut m), [5, 7, 1]);
        for _ in 0..60 {
            m.run_frame();
        }
        let footer = |m: &Gba| m.bus.cart.battery_data(0)[0x1_0000..].to_vec();
        assert_eq!(footer(&m)[..8], [0, 1, 1, 6, 0, 0, 1, 0x40], "one second passed");
        // It is part of a state, and shows again after one.
        let state = m.save();
        m.bus.write16(0x0800_00c8, 0);
        assert_eq!(registers(&mut m), [0x5a5a; 3]);
        m.load(&state).unwrap();
        assert_eq!(registers(&mut m), [5, 7, 1]);
        // The battery keeps it beside the save, and a save without is taken.
        let file = m.bus.cart.battery_data(1_000_000_000);
        m.bus.cart.load_battery_data(&file, 1_000_000_059).unwrap();
        assert_eq!(footer(&m)[..7], [0, 1, 1, 6, 0, 1, 0]);
        m.bus.cart.load_battery_data(&file[..0x1_0000], 1_000_000_000).unwrap();
        assert_eq!(footer(&m)[..7], [0x01, 0x09, 0x09, 0, 0x01, 0x46, 0x40]);
        assert!(m.bus.cart.load_battery_data(&file[..100], 0).is_err());
        // No clock, no registers.
        let mut m = gba();
        m.bus.write16(0x0800_00c8, 1);
        assert_eq!(m.bus.read16(0x0800_00c8), 0);
    }

    #[test]
    fn flash_tells_its_name_writes_and_erases() {
        for (name, kind, id) in [
            (&b"FLASH1M_V103"[..], SaveKind::Flash128, [0xc2, 0x09]),
            (b"FLASH512_V131", SaveKind::Flash64, [0x32, 0x1b]),
            (b"FLASH_V126", SaveKind::Flash64, [0x32, 0x1b]),
        ] {
            let mut m = cart_with(name);
            assert_eq!(m.bus.cart.save_kind, kind);
            flash(&mut m, 0x90);
            assert_eq!([m.bus.read8(0x0e00_0000), m.bus.read8(0x0e00_0001)], id);
            m.bus.write8(0x0e00_0000, 0xf0);
            assert_eq!(m.bus.read8(0x0e00_0000), 0xff);
            flash(&mut m, 0xa0);
            m.bus.write8(0x0e00_1234, 0x42);
            assert_eq!(m.bus.read8(0x0e00_1234), 0x42);
            // Erase the 4 KiB around it.
            flash(&mut m, 0x80);
            for (addr, v) in [(0x5555, 0xaa), (0x2aaa, 0x55), (0x1000, 0x30)] {
                m.bus.write8(0x0e00_0000 + addr, v);
            }
            assert_eq!(m.bus.read8(0x0e00_1234), 0xff);
        }
    }

    /// Send `bits` to the EEPROM through DMA 3.
    fn send(m: &mut Gba, bits: &[u16]) {
        for (i, &b) in bits.iter().enumerate() {
            m.bus.write16(0x0200_0000 + 2 * i as u32, b);
        }
        set_up_dma(m, 3, 0x0200_0000, 0x0d00_0000, bits.len() as u16, 0x8000);
    }

    #[test]
    fn eeprom_keeps_a_page() {
        let data = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
        for (address, size) in [(6, 0x200), (14, 0x2000)] {
            let mut m = cart_with(b"EEPROM_V124");
            assert_eq!(m.bus.read16(0x0d00_0000), 1, "ready");
            let page = 5u16;
            let bits = |head: [u16; 2], data: &[u8]| -> Vec<u16> {
                let mut v = head.to_vec();
                v.extend((0..address).rev().map(|i| page >> i & 1));
                v.extend(data.iter().flat_map(|b| (0..8).rev().map(move |i| u16::from(b >> i & 1))));
                v.push(0);
                v
            };
            send(&mut m, &bits([1, 0], &data));
            assert_eq!(m.bus.cart.sram.len(), size);
            assert_eq!(m.bus.cart.sram[40..48], data);
            assert_eq!(m.bus.read16(0x0d00_0000), 0, "busy");
            m.run_frame();
            assert_eq!(m.bus.read16(0x0d00_0000), 1, "ready again");
            // Read it back: four bits to skip, then the page.
            send(&mut m, &bits([1, 1], &[]));
            set_up_dma(&mut m, 3, 0x0d00_0000, 0x0202_0000, 68, 0x8000);
            let got: Vec<u8> = (0..8)
                .map(|i| (0..8).fold(0, |v, b| v << 1 | m.bus.ewram[0x2_0000 + 2 * (4 + i * 8 + b)]))
                .collect();
            assert_eq!(got, data);
            assert_eq!(m.bus.read16(0x0d00_0000), 1, "idle");
        }
    }

    #[test]
    fn cheats_hold_change_and_compare_memory() {
        let mut m = gba();
        let run = |m: &mut Gba, lines: &[&str]| {
            let mut c = crate::cheat::Cheats::new(true);
            lines.iter().for_each(|l| c.add_line(l).unwrap());
            m.set_cheats(&c.codes());
            m.run_frame();
        };
        m.bus.ewram[0x20] = 0xf0;
        run(&mut m, &[
            "02000010:63",
            "03000011:12345678",
            "82000014:03E7",
            "32000017:0142",
            "22000020:010F",
            "62000020:010F",
            "E2000022:0005",
            "42000100:0001+00020003:0004",
        ]);
        assert_eq!(m.bus.ewram[0x10..0x18], [0x63, 0, 0, 0, 0xe7, 3, 0, 0x42]);
        assert_eq!(m.bus.iwram[0x10..0x16], [0, 0x78, 0x56, 0x34, 0x12, 0]);
        assert_eq!(m.bus.ewram[0x20..0x23], [0x0f, 1, 5]);
        assert_eq!(m.bus.ewram[0x100..0x10c], [1, 0, 0, 0, 3, 0, 0, 0, 5, 0, 0, 0]);
        m.run_frame();
        assert_eq!(m.bus.ewram[0x22], 10, "adding goes on");
        // Each condition is about the one code after it.
        for (condition, holds) in [
            ("72000014:03E7", true), ("72000014:03E8", false),
            ("A2000014:03E7", false), ("A2000014:03E8", true),
            ("B2000014:FFFF", true), ("B2000014:03E7", false),
            ("C2000014:FFFF", false), ("C2000014:03E8", true),
            ("F2000014:0400", false), ("F2000014:0001", true),
            ("D0000020:0001", false), ("D0000020:0002", true),
        ] {
            m.set_buttons(key::B);
            m.bus.ewram[0x30..0x32].fill(0);
            run(&mut m, &[condition, "32000030:0001", "32000031:0001"]);
            assert_eq!(m.bus.ewram[0x30..0x32], [u8::from(holds), 1], "{condition}");
        }
        run(&mut m, &[]);
        m.bus.ewram[0x10] = 1;
        m.run_frame();
        assert_eq!(m.bus.ewram[0x10], 1, "off again");
    }
}

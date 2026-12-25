//! Sharp SM83: the CPU in the Game Boy, Game Boy Color, and in the Game Boy
//! Advance's sound chip.
//!
//! The CPU is bus-agnostic. [`Bus`] is called once per machine cycle
//! (4 T-cycles): a read, a write, or an idle cycle. Keeping that boundary
//! small makes the instruction tests independent of the machine's timing.

pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    /// An internal machine cycle with no memory access.
    fn idle(&mut self);
}

pub const Z: u8 = 0x80;
pub const N: u8 = 0x40;
pub const H: u8 = 0x20;
pub const C: u8 = 0x10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rr {
    Bc,
    De,
    Hl,
    Sp,
    Af,
}

#[derive(Clone, Debug)]
pub struct Cpu {
    pub a: u8,
    pub f: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub h: u8,
    pub l: u8,
    pub sp: u16,
    pub pc: u16,
    pub ime: bool,
    /// EI has run; interrupts are enabled after the next instruction (2 at
    /// the end of EI, 1 after the instruction that follows, 0 when live).
    pub ei_pending: u8,
    pub halted: bool,
    pub stopped: bool,
    /// The HALT bug: the next opcode fetch does not advance PC.
    pub halt_bug: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            a: 0,
            f: 0,
            b: 0,
            c: 0,
            d: 0,
            e: 0,
            h: 0,
            l: 0,
            sp: 0,
            pc: 0,
            ime: false,
            ei_pending: 0,
            halted: false,
            stopped: false,
            halt_bug: false,
        }
    }

    /// The state after the boot ROM hands over.
    pub fn post_boot(&mut self, cgb: bool) {
        *self = Self::new();
        self.a = if cgb { 0x11 } else { 0x01 };
        self.f = 0xb0;
        self.b = 0x00;
        self.c = 0x13;
        self.d = 0x00;
        self.e = 0xd8;
        self.h = 0x01;
        self.l = 0x4d;
        self.sp = 0xfffe;
        self.pc = 0x0100;
        self.ime = false;
    }

    #[inline]
    pub fn bc(&self) -> u16 {
        u16::from_be_bytes([self.b, self.c])
    }
    #[inline]
    pub fn de(&self) -> u16 {
        u16::from_be_bytes([self.d, self.e])
    }
    #[inline]
    pub fn hl(&self) -> u16 {
        u16::from_be_bytes([self.h, self.l])
    }
    #[inline]
    pub fn af(&self) -> u16 {
        u16::from_be_bytes([self.a, self.f & 0xf0])
    }
    #[inline]
    pub fn set_bc(&mut self, v: u16) {
        self.b = (v >> 8) as u8;
        self.c = v as u8;
    }
    #[inline]
    pub fn set_de(&mut self, v: u16) {
        self.d = (v >> 8) as u8;
        self.e = v as u8;
    }
    #[inline]
    pub fn set_hl(&mut self, v: u16) {
        self.h = (v >> 8) as u8;
        self.l = v as u8;
    }
    #[inline]
    pub fn set_af(&mut self, v: u16) {
        self.a = (v >> 8) as u8;
        self.f = v as u8 & 0xf0;
    }

    #[inline]
    fn flag(&self, bit: u8) -> bool {
        self.f & bit != 0
    }

    #[inline]
    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.pc);
        if self.halt_bug {
            self.halt_bug = false;
        } else {
            self.pc = self.pc.wrapping_add(1);
        }
        v
    }
    #[inline]
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus) as u16;
        let hi = self.fetch(bus) as u16;
        lo | (hi << 8)
    }
    #[inline]
    fn push16(&mut self, bus: &mut impl Bus, v: u16) {
        bus.idle();
        self.sp = self.sp.wrapping_sub(1);
        bus.write(self.sp, (v >> 8) as u8);
        self.sp = self.sp.wrapping_sub(1);
        bus.write(self.sp, v as u8);
    }
    #[inline]
    fn pop16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = bus.read(self.sp) as u16;
        self.sp = self.sp.wrapping_add(1);
        let hi = bus.read(self.sp) as u16;
        self.sp = self.sp.wrapping_add(1);
        lo | (hi << 8)
    }

    #[inline]
    fn r8(&self, i: u8) -> u8 {
        match i {
            0 => self.b,
            1 => self.c,
            2 => self.d,
            3 => self.e,
            4 => self.h,
            5 => self.l,
            7 => self.a,
            _ => unreachable!("no register at index {i}"),
        }
    }
    #[inline]
    fn set_r8(&mut self, i: u8, v: u8) {
        match i {
            0 => self.b = v,
            1 => self.c = v,
            2 => self.d = v,
            3 => self.e = v,
            4 => self.h = v,
            5 => self.l = v,
            7 => self.a = v,
            _ => unreachable!("no register at index {i}"),
        }
    }
    /// Read an operand register, or (HL) with its extra cycle.
    #[inline]
    fn read_arg(&mut self, bus: &mut impl Bus, i: u8) -> u8 {
        if i == 6 { bus.read(self.hl()) } else { self.r8(i) }
    }
    /// Write an operand register, or (HL) with its extra cycle.
    #[inline]
    fn write_arg(&mut self, bus: &mut impl Bus, i: u8, v: u8) {
        if i == 6 {
            bus.write(self.hl(), v);
        } else {
            self.set_r8(i, v);
        }
    }

    fn get_rr(&self, rr: Rr) -> u16 {
        match rr {
            Rr::Bc => self.bc(),
            Rr::De => self.de(),
            Rr::Hl => self.hl(),
            Rr::Sp => self.sp,
            Rr::Af => self.af(),
        }
    }
    fn set_rr(&mut self, rr: Rr, v: u16) {
        match rr {
            Rr::Bc => self.set_bc(v),
            Rr::De => self.set_de(v),
            Rr::Hl => self.set_hl(v),
            Rr::Sp => self.sp = v,
            Rr::Af => self.set_af(v),
        }
    }

    #[inline]
    fn cond(&self, i: u8) -> bool {
        match i {
            0 => !self.flag(Z),
            1 => self.flag(Z),
            2 => !self.flag(C),
            _ => self.flag(C),
        }
    }

    // ---- ALU -----------------------------------------------------------

    #[inline]
    fn alu_add(&mut self, v: u8) {
        let a = self.a;
        let r = a.wrapping_add(v);
        self.f = (if r == 0 { Z } else { 0 })
            | if (a & 0xf) + (v & 0xf) > 0xf { H } else { 0 }
            | if (a as u16) + (v as u16) > 0xff { C } else { 0 };
        self.a = r;
    }
    #[inline]
    fn alu_adc(&mut self, v: u8) {
        let a = self.a;
        let cy = self.flag(C) as u8;
        let r = a.wrapping_add(v).wrapping_add(cy);
        self.f = (if r == 0 { Z } else { 0 })
            | if (a & 0xf) + (v & 0xf) + cy > 0xf { H } else { 0 }
            | if (a as u16) + (v as u16) + (cy as u16) > 0xff { C } else { 0 };
        self.a = r;
    }
    #[inline]
    fn alu_sub(&mut self, v: u8) {
        let a = self.a;
        let r = a.wrapping_sub(v);
        self.f = N
            | if r == 0 { Z } else { 0 }
            | if (a & 0xf) < (v & 0xf) { H } else { 0 }
            | if a < v { C } else { 0 };
        self.a = r;
    }
    #[inline]
    fn alu_sbc(&mut self, v: u8) {
        let a = self.a;
        let cy = self.flag(C) as u8;
        let r = a.wrapping_sub(v).wrapping_sub(cy);
        self.f = N
            | if r == 0 { Z } else { 0 }
            | if (a & 0xf) < (v & 0xf) + cy { H } else { 0 }
            | if (a as u16) < (v as u16) + (cy as u16) { C } else { 0 };
        self.a = r;
    }
    #[inline]
    fn alu_and(&mut self, v: u8) {
        self.a &= v;
        self.f = H | if self.a == 0 { Z } else { 0 };
    }
    #[inline]
    fn alu_xor(&mut self, v: u8) {
        self.a ^= v;
        self.f = if self.a == 0 { Z } else { 0 };
    }
    #[inline]
    fn alu_or(&mut self, v: u8) {
        self.a |= v;
        self.f = if self.a == 0 { Z } else { 0 };
    }
    #[inline]
    fn alu_cp(&mut self, v: u8) {
        let a = self.a;
        let r = a.wrapping_sub(v);
        self.f = N
            | if r == 0 { Z } else { 0 }
            | if (a & 0xf) < (v & 0xf) { H } else { 0 }
            | if a < v { C } else { 0 };
    }
    #[inline]
    fn alu_op(&mut self, op: u8, v: u8) {
        match op {
            0 => self.alu_add(v),
            1 => self.alu_adc(v),
            2 => self.alu_sub(v),
            3 => self.alu_sbc(v),
            4 => self.alu_and(v),
            5 => self.alu_xor(v),
            6 => self.alu_or(v),
            _ => self.alu_cp(v),
        }
    }

    fn alu16_add_hl(&mut self, bus: &mut impl Bus, v: u16) {
        bus.idle();
        let hl = self.hl();
        let r = hl.wrapping_add(v);
        self.f = (self.f & Z)
            | if (hl & 0x0fff) + (v & 0x0fff) > 0x0fff { H } else { 0 }
            | if (hl as u32) + (v as u32) > 0xffff { C } else { 0 };
        self.set_hl(r);
    }

    #[inline]
    fn inc8(&mut self, v: u8) -> u8 {
        let r = v.wrapping_add(1);
        self.f = (self.f & C) | if r == 0 { Z } else { 0 } | if v & 0xf == 0xf { H } else { 0 };
        r
    }
    #[inline]
    fn dec8(&mut self, v: u8) -> u8 {
        let r = v.wrapping_sub(1);
        self.f = (self.f & C) | N | if r == 0 { Z } else { 0 } | if v & 0xf == 0 { H } else { 0 };
        r
    }

    fn add_sp_r8(&mut self, r8: u8) -> u16 {
        let e = r8 as i8 as i16 as u16;
        let sp = self.sp;
        let r = sp.wrapping_add(e);
        self.f = if (sp & 0xf) + (r8 as u16 & 0xf) > 0xf { H } else { 0 }
            | if (sp & 0xff) + (r8 as u16) > 0xff { C } else { 0 };
        r
    }

    fn daa(&mut self) {
        let mut a = self.a;
        let mut carry = self.flag(C);
        let n = self.flag(N);
        let h = self.flag(H);
        if !n {
            if carry || a > 0x99 {
                a = a.wrapping_add(0x60);
                carry = true;
            }
            if h || (a & 0x0f) > 0x09 {
                a = a.wrapping_add(0x06);
            }
        } else {
            if carry {
                a = a.wrapping_sub(0x60);
            }
            if h {
                a = a.wrapping_sub(0x06);
            }
        }
        self.a = a;
        self.f = (if a == 0 { Z } else { 0 }) | (if n { N } else { 0 }) | (if carry { C } else { 0 });
    }

    // ---- CB prefix -----------------------------------------------------

    #[inline(always)]
    fn cb_op(&mut self, bus: &mut impl Bus, cb: u8) {
        let reg = cb & 7;
        let bit = (cb >> 3) & 7;
        let op = cb >> 6;
        let v = self.read_arg(bus, reg);
        match op {
            0 => {
                let (r, c) = match bit {
                    0 => {
                        // RLC
                        let c = v >> 7;
                        ((v << 1) | c, c)
                    }
                    1 => {
                        // RRC
                        let c = v & 1;
                        ((v >> 1) | (c << 7), c)
                    }
                    2 => {
                        // RL
                        let c = self.flag(C) as u8;
                        ((v << 1) | c, v >> 7)
                    }
                    3 => {
                        // RR
                        let c = self.flag(C) as u8;
                        ((v >> 1) | (c << 7), v & 1)
                    }
                    4 => {
                        // SLA
                        (v << 1, v >> 7)
                    }
                    5 => {
                        // SRA
                        ((v >> 1) | (v & 0x80), v & 1)
                    }
                    6 => {
                        // SWAP
                        (v.rotate_left(4), 0)
                    }
                    _ => {
                        // SRL
                        (v >> 1, v & 1)
                    }
                };
                self.f = if r == 0 { Z } else { 0 } | if c != 0 { C } else { 0 };
                self.write_arg(bus, reg, r);
            }
            1 => {
                // BIT
                self.f = (self.f & C) | H | if v & (1 << bit) == 0 { Z } else { 0 };
            }
            2 => {
                // RES
                self.write_arg(bus, reg, v & !(1 << bit));
            }
            _ => {
                // SET
                self.write_arg(bus, reg, v | (1 << bit));
            }
        }
    }

    #[inline(never)]
    fn cb_page(&mut self, bus: &mut impl Bus, cb: u8) {
        each_opcode!(cb, cb => self.cb_op(bus, cb));
    }

    // ---- One instruction -----------------------------------------------

    /// Execute one instruction. Each [`Bus`] call is one machine cycle
    /// (4 T-cycles). A halted or stopped CPU does one idle cycle.
    pub fn step(&mut self, bus: &mut impl Bus) {
        if self.halted || self.stopped {
            bus.idle();
            return;
        }
        let op = self.fetch(bus);
        each_opcode!(op, op => self.execute(bus, op));
        // EI: one more instruction runs before interrupts go live.
        if self.ei_pending > 0 {
            self.ei_pending -= 1;
            if self.ei_pending == 0 {
                self.ime = true;
            }
        }
    }

    /// Called with a constant `op` only, so each opcode becomes code of its
    /// own, without the lookups of registers and operations below.
    #[inline(always)]
    fn execute(&mut self, bus: &mut impl Bus, op: u8) {
        match op {
            0x00 => {}
            // LD rr, d16
            0x01 | 0x11 | 0x21 | 0x31 => {
                let v = self.fetch16(bus);
                self.set_rr([Rr::Bc, Rr::De, Rr::Hl, Rr::Sp][(op >> 4) as usize], v);
            }
            // LD (BC/DE),A ; LDI/LDD (HL),A
            0x02 => bus.write(self.bc(), self.a),
            0x12 => bus.write(self.de(), self.a),
            0x22 => {
                let hl = self.hl();
                bus.write(hl, self.a);
                self.set_hl(hl.wrapping_add(1));
            }
            0x32 => {
                let hl = self.hl();
                bus.write(hl, self.a);
                self.set_hl(hl.wrapping_sub(1));
            }
            // INC rr / DEC rr
            0x03 | 0x13 | 0x23 | 0x33 => {
                bus.idle();
                let rr = [Rr::Bc, Rr::De, Rr::Hl, Rr::Sp][(op >> 4) as usize];
                let v = self.get_rr(rr).wrapping_add(1);
                self.set_rr(rr, v);
            }
            0x0b | 0x1b | 0x2b | 0x3b => {
                bus.idle();
                let rr = [Rr::Bc, Rr::De, Rr::Hl, Rr::Sp][(op >> 4) as usize];
                let v = self.get_rr(rr).wrapping_sub(1);
                self.set_rr(rr, v);
            }
            // LD A,(BC/DE) ; LDI/LDD A,(HL)
            0x0a => self.a = bus.read(self.bc()),
            0x1a => self.a = bus.read(self.de()),
            0x2a => {
                let hl = self.hl();
                self.a = bus.read(hl);
                self.set_hl(hl.wrapping_add(1));
            }
            0x3a => {
                let hl = self.hl();
                self.a = bus.read(hl);
                self.set_hl(hl.wrapping_sub(1));
            }
            // ADD HL,rr
            0x09 | 0x19 | 0x29 | 0x39 => {
                let rr = [Rr::Bc, Rr::De, Rr::Hl, Rr::Sp][(op >> 4) as usize];
                let v = self.get_rr(rr);
                self.alu16_add_hl(bus, v);
            }
            // INC r / INC (HL)
            0x04 | 0x0c | 0x14 | 0x1c | 0x24 | 0x2c | 0x34 | 0x3c => {
                let r = (op >> 3) & 7;
                let v = self.read_arg(bus, r);
                let v = self.inc8(v);
                self.write_arg(bus, r, v);
            }
            // DEC r / DEC (HL)
            0x05 | 0x0d | 0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d => {
                let r = (op >> 3) & 7;
                let v = self.read_arg(bus, r);
                let v = self.dec8(v);
                self.write_arg(bus, r, v);
            }
            // LD r, d8 / LD (HL), d8
            0x06 | 0x0e | 0x16 | 0x1e | 0x26 | 0x2e | 0x36 | 0x3e => {
                let r = (op >> 3) & 7;
                let v = self.fetch(bus);
                self.write_arg(bus, r, v);
            }
            0x07 => {
                // RLCA
                let c = self.a >> 7;
                self.a = (self.a << 1) | c;
                self.f = if c != 0 { C } else { 0 };
            }
            0x0f => {
                // RRCA
                let c = self.a & 1;
                self.a = (self.a >> 1) | (c << 7);
                self.f = if c != 0 { C } else { 0 };
            }
            0x17 => {
                // RLA
                let c = self.flag(C) as u8;
                let new_c = self.a >> 7;
                self.a = (self.a << 1) | c;
                self.f = if new_c != 0 { C } else { 0 };
            }
            0x1f => {
                // RRA
                let c = self.flag(C) as u8;
                let new_c = self.a & 1;
                self.a = (self.a >> 1) | (c << 7);
                self.f = if new_c != 0 { C } else { 0 };
            }
            0x08 => {
                // LD (a16), SP
                let addr = self.fetch16(bus);
                bus.write(addr, self.sp as u8);
                bus.write(addr.wrapping_add(1), (self.sp >> 8) as u8);
            }
            0x10 => {
                // STOP
                bus.idle();
                bus.idle();
                self.stopped = true;
            }
            0x18 => {
                // JR r8
                let e = self.fetch(bus) as i8 as i16 as u16;
                bus.idle();
                self.pc = self.pc.wrapping_add(e);
            }
            0x20 | 0x28 | 0x30 | 0x38 => {
                // JR cc, r8
                let e = self.fetch(bus) as i8 as i16 as u16;
                if self.cond((op >> 3) & 3) {
                    bus.idle();
                    self.pc = self.pc.wrapping_add(e);
                }
            }
            0x27 => {
                // DAA
                self.daa();
            }
            0x2f => {
                // CPL
                self.a = !self.a;
                self.f |= N | H;
            }
            0x37 => {
                // SCF
                self.f = (self.f & Z) | C;
            }
            0x3f => {
                // CCF
                self.f = (self.f & Z) | if self.flag(C) { 0 } else { C };
            }
            // LD r, r' (0x76 = HALT)
            0x40..=0x7f => {
                if op == 0x76 {
                    bus.idle();
                    bus.idle();
                    self.halted = true;
                } else {
                    let dst = (op >> 3) & 7;
                    let src = op & 7;
                    let v = self.read_arg(bus, src);
                    self.write_arg(bus, dst, v);
                }
            }
            // ALU A, r
            0x80..=0xbf => {
                let r = op & 7;
                let v = self.read_arg(bus, r);
                self.alu_op((op >> 3) & 7, v);
            }
            // ALU A, d8
            0xc6 | 0xce | 0xd6 | 0xde | 0xe6 | 0xee | 0xf6 | 0xfe => {
                let v = self.fetch(bus);
                self.alu_op((op >> 3) & 7, v);
            }
            // RET cc
            0xc0 | 0xc8 | 0xd0 | 0xd8 => {
                bus.idle();
                if self.cond((op >> 3) & 3) {
                    let v = self.pop16(bus);
                    bus.idle();
                    self.pc = v;
                }
            }
            0xc9 => {
                // RET
                let v = self.pop16(bus);
                bus.idle();
                self.pc = v;
            }
            0xd9 => {
                // RETI
                let v = self.pop16(bus);
                bus.idle();
                self.pc = v;
                self.ime = true;
                self.ei_pending = 0;
            }
            // POP rr
            0xc1 | 0xd1 | 0xe1 | 0xf1 => {
                let v = self.pop16(bus);
                self.set_rr([Rr::Bc, Rr::De, Rr::Hl, Rr::Af][((op >> 4) & 3) as usize], v);
            }
            // PUSH rr
            0xc5 | 0xd5 | 0xe5 | 0xf5 => {
                let v = self.get_rr([Rr::Bc, Rr::De, Rr::Hl, Rr::Af][((op >> 4) & 3) as usize]);
                self.push16(bus, v);
            }
            // CALL a16 / CALL cc, a16
            0xcd => {
                let addr = self.fetch16(bus);
                self.push16(bus, self.pc);
                self.pc = addr;
            }
            0xc4 | 0xcc | 0xd4 | 0xdc => {
                let addr = self.fetch16(bus);
                if self.cond((op >> 3) & 3) {
                    self.push16(bus, self.pc);
                    self.pc = addr;
                }
            }
            // RST
            0xc7 | 0xcf | 0xd7 | 0xdf | 0xe7 | 0xef | 0xf7 | 0xff => {
                self.push16(bus, self.pc);
                self.pc = (op & 0x38) as u16;
            }
            // JP cc, a16
            0xc2 | 0xca | 0xd2 | 0xda => {
                let addr = self.fetch16(bus);
                if self.cond((op >> 3) & 3) {
                    bus.idle();
                    self.pc = addr;
                }
            }
            0xc3 => {
                // JP a16
                let addr = self.fetch16(bus);
                bus.idle();
                self.pc = addr;
            }
            0xe9 => self.pc = self.hl(),
            // LDH (a8),A / LDH A,(a8)
            0xe0 => {
                let a = self.fetch(bus) as u16;
                bus.write(0xff00 | a, self.a);
            }
            0xf0 => {
                let a = self.fetch(bus) as u16;
                self.a = bus.read(0xff00 | a);
            }
            // LD (C),A / LD A,(C)
            0xe2 => bus.write(0xff00 | self.c as u16, self.a),
            0xf2 => self.a = bus.read(0xff00 | self.c as u16),
            // LD (a16),A / LD A,(a16)
            0xea => {
                let addr = self.fetch16(bus);
                bus.write(addr, self.a);
            }
            0xfa => {
                let addr = self.fetch16(bus);
                self.a = bus.read(addr);
            }
            // ADD SP, r8
            0xe8 => {
                let e = self.fetch(bus);
                bus.idle();
                bus.idle();
                self.sp = self.add_sp_r8(e);
            }
            // LD HL, SP+r8
            0xf8 => {
                let e = self.fetch(bus);
                bus.idle();
                let r = self.add_sp_r8(e);
                self.set_hl(r);
            }
            0xf9 => {
                // LD SP, HL
                bus.idle();
                self.sp = self.hl();
            }
            0xf3 => {
                // DI
                self.ime = false;
                self.ei_pending = 0;
            }
            0xfb => {
                // EI
                self.ei_pending = 2;
            }
            0xcb => {
                let cb = self.fetch(bus);
                self.cb_page(bus, cb);
            }
            _ => {
                // An illegal opcode locks the CPU up for good.
                self.ime = false;
                self.pc = self.pc.wrapping_sub(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flat 64K RAM bus that records every machine cycle.
    struct Flat {
        mem: [u8; 65536],
        trace: Vec<(u16, u8, u8)>, // addr, kind (0 r, 1 w, 2 idle), val
        last: (u16, u8),
    }

    impl Flat {
        fn new() -> Self {
            Self { mem: [0; 65536], trace: Vec::new(), last: (0, 0) }
        }
    }

    impl Bus for Flat {
        fn read(&mut self, addr: u16) -> u8 {
            let v = self.mem[addr as usize];
            self.last = (addr, v);
            self.trace.push((addr, 0, v));
            v
        }
        fn write(&mut self, addr: u16, value: u8) {
            self.mem[addr as usize] = value;
            self.last = (addr, value);
            self.trace.push((addr, 1, value));
        }
        fn idle(&mut self) {
            self.trace.push((self.last.0, 2, self.last.1));
        }
    }

    #[test]
    fn nop_is_one_m_cycle() {
        let mut bus = Flat::new();
        bus.mem[0] = 0x00;
        let mut cpu = Cpu::new();
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 1);
        assert_eq!(bus.trace, vec![(0, 0, 0x00)]);
    }

    #[test]
    fn push_writes_high_byte_first() {
        let mut bus = Flat::new();
        bus.mem[0] = 0xc5; // PUSH BC
        bus.mem[1] = 0x12;
        let mut cpu = Cpu::new();
        cpu.b = 0xab;
        cpu.c = 0xcd;
        cpu.sp = 0x8000;
        cpu.step(&mut bus);
        assert_eq!(cpu.sp, 0x7ffe);
        assert_eq!(bus.mem[0x7fff], 0xab);
        assert_eq!(bus.mem[0x7ffe], 0xcd);
        assert_eq!(bus.trace.iter().map(|c| c.1).collect::<Vec<_>>(), vec![0, 2, 1, 1]);
    }
}

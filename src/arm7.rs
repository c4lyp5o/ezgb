//! ARM7TDMI: the CPU in the Game Boy Advance (ARMv4T: 32-bit ARM and 16-bit
//! Thumb instruction sets, 7 processor modes, a 16-register banked file).
//!
//! The core is bus-agnostic through [`ArmBus`], like the SM83 core through
//! `Bus`. Registers are plain `u32` and the flags live in the CPSR.
//!
//! `r[15]` holds the address of the next instruction to fetch (the "pc").
//! Reading R15 as an operand yields `pc + 8` in ARM state or `pc + 4` in Thumb
//! state; the field is bumped by the instruction size before the instruction
//! executes. Branching writes `r[15]` directly.

pub const N: u32 = 1 << 31;
pub const Z: u32 = 1 << 30;
pub const C: u32 = 1 << 29;
pub const V: u32 = 1 << 28;
pub const I: u32 = 1 << 7;
pub const F: u32 = 1 << 6;
pub const T: u32 = 1 << 5;

pub const MODE_USR: u32 = 0x10;
pub const MODE_FIQ: u32 = 0x11;
pub const MODE_IRQ: u32 = 0x12;
pub const MODE_SVC: u32 = 0x13;
pub const MODE_ABT: u32 = 0x17;
pub const MODE_UND: u32 = 0x1b;
pub const MODE_SYS: u32 = 0x1f;

/// Memory as the CPU sees it. Reads and writes are by address and size;
/// `fetch16`/`fetch32` are instruction fetches (the GBA bus widens them where
/// hardware does, and a test bus can tell them apart).
pub trait ArmBus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, value: u8);
    fn write16(&mut self, addr: u32, value: u16);
    fn write32(&mut self, addr: u32, value: u32);
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }
    fn fetch32(&mut self, addr: u32) -> u32 {
        self.read32(addr)
    }
    /// Software interrupt (BIOS SWI) hook. `comment` is the SWI immediate
    /// (24-bit for ARM, 8-bit for Thumb). Return true if the call was
    /// emulated (HLE) and execution just continues; false to take the
    /// normal SVC exception instead.
    fn swi(&mut self, _comment: u32) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub struct Arm7 {
    /// The visible register file. `r[15]` is the instruction fetch pointer.
    pub r: [u32; 16],
    pub cpsr: u32,
    /// Banked registers for the non-User modes.
    pub r_fiq: [u32; 7], // r8-r14
    pub r_svc: [u32; 2], // r13, r14
    pub r_abt: [u32; 2],
    pub r_irq: [u32; 2],
    pub r_und: [u32; 2],
    /// The User/System bank's SP and LR. Visible r[13]/r[14] always hold the
    /// current mode's pair; this is where the user pair lives when another
    /// mode is active (and vice versa).
    pub r_user: [u32; 2],
    /// SPSRs in the order fiq, svc, abt, irq, und.
    pub spsr: [u32; 5],
    /// Set when the next fetch should be the reset vector; not used by the core.
    pub halted: bool,
    /// The ARM7TDMI's two-entry prefetch queue: `pipe[0]` is the instruction
    /// about to execute, `pipe[1]` the one after it, and `pipe_addr` is the
    /// bus address the next fetch will read. `pipe_thumb` records the state
    /// the queue was filled in, so a state switch refills it.
    pub pipe: [u32; 2],
    pub pipe_addr: u32,
    pub pipe_valid: bool,
    pub pipe_thumb: bool,
}

impl Default for Arm7 {
    fn default() -> Self {
        Self::new()
    }
}

impl Arm7 {
    pub fn new() -> Self {
        let mut c = Self {
            r: [0; 16],
            cpsr: MODE_SVC | I | F,
            r_fiq: [0; 7],
            r_svc: [0; 2],
            r_abt: [0; 2],
            r_irq: [0; 2],
            r_und: [0; 2],
            r_user: [0; 2],
            spsr: [0; 5],
            halted: false,
            pipe: [0; 2],
            pipe_addr: 0,
            pipe_valid: false,
            pipe_thumb: false,
        };
        c.r[15] = 0;
        c
    }

    #[inline]
    pub fn thumb(&self) -> bool {
        self.cpsr & T != 0
    }

    #[inline]
    pub fn mode(&self) -> u32 {
        self.cpsr & 0x1f
    }

    #[inline]
    fn biased_pc(&self) -> u32 {
        self.r[15] + if self.thumb() { 2 } else { 4 }
    }

    /// Read a register as an instruction operand (R15 is biased).
    #[inline]
    pub fn reg(&self, n: usize) -> u32 {
        if n == 15 {
            self.biased_pc()
        } else {
            self.r[n]
        }
    }

    #[inline]
    pub fn set_reg(&mut self, n: usize, v: u32) {
        if n == 15 {
            self.branch(v);
        } else {
            self.r[n] = v;
        }
    }

    /// Write R15 (branch). A data-written PC keeps its low bits (the next
    /// fetch masks them, but the architectural R15 the vectors compare is the
    /// raw value); the Thumb state keeps only bit 0 clear.
    #[inline]
    pub fn branch(&mut self, addr: u32) {
        self.r[15] = if self.thumb() { addr & !1 } else { addr };
        // A PC write flushes the prefetch queue.
        self.pipe_valid = false;
    }

    /// Fetch the next instruction through the two-entry prefetch queue.
    /// `r[15]` is the address of the instruction being executed (the caller
    /// bumps it by the instruction size before executing). A branch or a CPSR
    /// write clears `pipe_valid`, so the next fetch refills from the new PC.
    fn prefetch(&mut self, bus: &mut impl ArmBus) -> u32 {
        let thumb = self.thumb();
        if !self.pipe_valid || self.pipe_thumb != thumb {
            self.fill_pipe(bus, thumb);
        }
        let instr = self.pipe[0];
        self.pipe[0] = self.pipe[1];
        self.pipe[1] = if thumb {
            bus.fetch16(self.pipe_addr) as u32
        } else {
            bus.fetch32(self.pipe_addr)
        };
        self.pipe_addr = self.pipe_addr.wrapping_add(if thumb { 2 } else { 4 });
        instr
    }

    /// Fill both queue slots from `r[15]` in the given state.
    fn fill_pipe(&mut self, bus: &mut impl ArmBus, thumb: bool) {
        self.pipe_thumb = thumb;
        self.pipe_valid = true;
        let base = self.r[15];
        if thumb {
            let b = base & !1;
            self.pipe[0] = bus.fetch16(b) as u32;
            self.pipe[1] = bus.fetch16(b.wrapping_add(2)) as u32;
            self.pipe_addr = b.wrapping_add(4);
        } else {
            let b = base & !3;
            self.pipe[0] = bus.fetch32(b);
            self.pipe[1] = bus.fetch32(b.wrapping_add(4));
            self.pipe_addr = b.wrapping_add(8);
        }
    }

    #[inline]
    fn flag(&self, f: u32) -> bool {
        self.cpsr & f != 0
    }

    #[inline]
    fn set_flag(&mut self, f: u32, on: bool) {
        if on {
            self.cpsr |= f;
        } else {
            self.cpsr &= !f;
        }
    }

    #[inline]
    fn set_nz(&mut self, v: u32) {
        self.set_flag(N, v & N != 0);
        self.set_flag(Z, v == 0);
    }

    #[inline]
    fn set_c(&mut self, c: bool) {
        self.set_flag(C, c);
    }

    #[inline]
    fn set_v(&mut self, v: bool) {
        self.set_flag(V, v);
    }

    /// Snapshot the registers the way the ARM7TDMI test vectors present
    /// them: `r` is the User view (R0-R15, R15 architectural with bias),
    /// `banked` is fiq r8-r14 (7), then svc, abt, irq, und pairs (2 each).
    /// The currently active mode's own bank is read from the live registers.
    pub fn vector_snapshot(&self) -> ([u32; 16], [u32; 15]) {
        let mode = self.mode();
        let bias = if self.thumb() { 4 } else { 8 };
        let mut r = self.r;
        r[15] = self.r[15].wrapping_add(bias);
        let mut banked = [0u32; 15];

        // FIQ bank r8-r14 (live when in FIQ, r_fiq otherwise) and the user's
        // r8-r14 (stashed in r_fiq while in FIQ).
        let fiq_live = mode == MODE_FIQ;
        banked[0..7].copy_from_slice(if fiq_live { &self.r[8..15] } else { &self.r_fiq[0..7] });
        if fiq_live {
            r[8..15].copy_from_slice(&self.r_fiq[0..7]);
        }

        // Each mode's own SP/LR: the live pair when active, the bank otherwise.
        let pairs = [
            (MODE_SVC, self.r_svc),
            (MODE_ABT, self.r_abt),
            (MODE_IRQ, self.r_irq),
            (MODE_UND, self.r_und),
        ];
        for (k, (m, bank)) in pairs.iter().enumerate() {
            let off = 7 + k * 2;
            let live = mode == *m;
            banked[off] = if live { self.r[13] } else { bank[0] };
            banked[off + 1] = if live { self.r[14] } else { bank[1] };
        }

        // The user pair from the vector's point of view: the visible pair in
        // USR/SYS, r_fiq's last two when in FIQ, else the saved r_user.
        if !fiq_live && mode != MODE_USR && mode != MODE_SYS {
            r[13] = self.r_user[0];
            r[14] = self.r_user[1];
        }
        (r, banked)
    }

    // ---- mode switching and banking ------------------------------------

    /// Save a non-FIQ mode's visible r13/r14 into its bank (USR/SYS into
    /// r_user). FIQ is handled by swapping r8-r14 with r_fiq in `switch_mode`.
    /// Make the User-bank registers visible for an STM^/LDM^ transfer.
    /// In FIQ mode r8-r14 are swapped with r_fiq (which then holds the user
    /// values); in every other mode only r13/r14 differ.
    fn enter_user_bank(&mut self) {
        if self.mode() == MODE_FIQ {
            self.swap_fiq();
        } else {
            let mode = self.mode();
            self.save_bank(mode);
            self.load_bank(MODE_USR);
        }
    }

    fn leave_user_bank(&mut self) {
        if self.mode() == MODE_FIQ {
            self.swap_fiq();
        } else {
            // Save the (possibly just-loaded) user pair back, then restore
            // the mode's own pair.
            self.r_user[0] = self.r[13];
            self.r_user[1] = self.r[14];
            let mode = self.mode();
            self.load_bank(mode);
        }
    }

    fn save_bank(&mut self, mode: u32) {
        if mode == MODE_FIQ {
            // In FIQ mode r8-r14 are swapped, not banked by save/load.
            return;
        }
        match mode {
            MODE_SVC => {
                self.r_svc[0] = self.r[13];
                self.r_svc[1] = self.r[14];
            }
            MODE_ABT => {
                self.r_abt[0] = self.r[13];
                self.r_abt[1] = self.r[14];
            }
            MODE_IRQ => {
                self.r_irq[0] = self.r[13];
                self.r_irq[1] = self.r[14];
            }
            MODE_UND => {
                self.r_und[0] = self.r[13];
                self.r_und[1] = self.r[14];
            }
            _ => {
                self.r_user[0] = self.r[13];
                self.r_user[1] = self.r[14];
            }
        }
    }

    fn load_bank(&mut self, mode: u32) {
        if mode == MODE_FIQ {
            return;
        }
        match mode {
            MODE_SVC => {
                self.r[13] = self.r_svc[0];
                self.r[14] = self.r_svc[1];
            }
            MODE_ABT => {
                self.r[13] = self.r_abt[0];
                self.r[14] = self.r_abt[1];
            }
            MODE_IRQ => {
                self.r[13] = self.r_irq[0];
                self.r[14] = self.r_irq[1];
            }
            MODE_UND => {
                self.r[13] = self.r_und[0];
                self.r[14] = self.r_und[1];
            }
            _ => {
                self.r[13] = self.r_user[0];
                self.r[14] = self.r_user[1];
            }
        }
    }

    /// Swap the visible r8-r14 with r_fiq. Entering FIQ this brings the FIQ
    /// bank in and stashes the user's r8-r14; leaving does the reverse.
    fn swap_fiq(&mut self) {
        // Swap r8-r14 (FIQ's bank) but not r15 (PC).
        for (a, b) in self.r[8..15].iter_mut().zip(self.r_fiq.iter_mut()) {
            std::mem::swap(a, b);
        }
    }

    /// Change the processor mode, banking the visible registers away and back.
    fn set_mode(&mut self, new_mode: u32) {
        let old = self.mode();
        if old == new_mode {
            return;
        }
        if old == MODE_FIQ {
            // Leaving FIQ: the user's r8-r14 come back in, then the user pair
            // is stashed before the new mode's pair is loaded.
            self.swap_fiq();
            self.r_user = [self.r[13], self.r[14]];
        } else {
            self.save_bank(old);
        }
        self.cpsr = (self.cpsr & !0x1f) | (new_mode & 0x1f);
        if new_mode == MODE_FIQ {
            // The user pair becomes visible, then swaps out for the FIQ bank.
            self.r[13] = self.r_user[0];
            self.r[14] = self.r_user[1];
            self.swap_fiq();
        } else {
            self.load_bank(new_mode);
        }
    }

    fn spsr_index(mode: u32) -> Option<usize> {
        match mode {
            MODE_FIQ => Some(0),
            MODE_SVC => Some(1),
            MODE_ABT => Some(2),
            MODE_IRQ => Some(3),
            MODE_UND => Some(4),
            _ => None,
        }
    }

    pub fn get_spsr(&self) -> u32 {
        // NBA: GetSPSR() returns the stored value with bit 4 forced on read
        // (CPSR/SPSR bit 4 is always one on the ARM7TDMI).
        let v = match Self::spsr_index(self.mode()) {
            Some(i) => self.spsr[i],
            None => self.cpsr,
        };
        v | 0x10
    }

    /// Write the CPSR (MSR / exception return), banking as the mode changes.
    ///
    /// NBA keeps `r15` as the architectural value and just does `+= 4` at
    /// the end of an ARM instruction regardless of T, so an MSR that toggles
    /// the T bit leaves the same number in r15. This core stores the fetch
    /// pointer (architectural value minus the 8/4 state bias), so when T flips
    /// we shift the stored pointer by 4 to keep the architectural value fixed.
    pub fn write_cpsr(&mut self, v: u32) {
        self.pipe_valid = false;
        let old_thumb = self.thumb();
        let new_thumb = v & T != 0;
        let old = self.mode();
        let new = v & 0x1f;
        if new != old {
            self.set_mode(new);
        }
        self.cpsr = v;
        if new_thumb != old_thumb {
            if new_thumb {
                self.r[15] = self.r[15].wrapping_add(4);
            } else {
                self.r[15] = self.r[15].wrapping_sub(4);
            }
        }
    }

    // ---- flags arithmetic ------------------------------------------------

    fn add_flags(&mut self, a: u32, b: u32, carry_in: u32) -> u32 {
        let sum = a as u64 + b as u64 + carry_in as u64;
        let res = sum as u32;
        self.set_nz(res);
        self.set_c(sum > 0xffff_ffff);
        self.set_v(((a ^ res) & (b ^ res) & N) != 0);
        res
    }

    fn sub_flags(&mut self, a: u32, b: u32, carry_in: u32) -> u32 {
        // a - b - (1 - carry_in)
        let diff = a as i64 - b as i64 - (1 - carry_in as i64);
        let res = diff as u32;
        self.set_nz(res);
        self.set_c(diff >= 0);
        self.set_v(((a ^ b) & (a ^ res) & N) != 0);
        res
    }

    /// Arithmetic shift/rotate for an immediate amount 0..=31 (ARM immediate
    /// shift form: LSR #0 means LSR #32, ASR #0 means ASR #32).
    fn shift_imm(&self, value: u32, shift_type: u32, amount: u32, carry_in: bool) -> (u32, bool) {
        match shift_type {
            0 => {
                // LSL
                if amount == 0 {
                    (value, carry_in)
                } else {
                    (value << amount, value >> (32 - amount) & 1 != 0)
                }
            }
            1 => {
                // LSR
                if amount == 0 {
                    (0, value & N != 0)
                } else {
                    (value >> amount, value >> (amount - 1) & 1 != 0)
                }
            }
            2 => {
                // ASR
                if amount == 0 {
                    let out = if value & N != 0 { 0xffff_ffff } else { 0 };
                    (out, value & N != 0)
                } else {
                    (
                        ((value as i32) >> amount) as u32,
                        (value as i32 >> (amount - 1)) & 1 != 0,
                    )
                }
            }
            _ => {
                // ROR
                if amount == 0 {
                    // RRX
                    let out = (carry_in as u32) << 31 | value >> 1;
                    (out, value & 1 != 0)
                } else {
                    (value.rotate_right(amount), value >> (amount - 1) & 1 != 0)
                }
            }
        }
    }

    /// Shift by a register-specified amount (0..=255).
    fn shift_reg(&self, value: u32, shift_type: u32, amount: u32, carry_in: bool) -> (u32, bool) {
        if amount == 0 {
            return (value, carry_in);
        }
        match shift_type {
            0 => {
                if amount < 32 {
                    (value << amount, value >> (32 - amount) & 1 != 0)
                } else if amount == 32 {
                    (0, value & 1 != 0)
                } else {
                    (0, false)
                }
            }
            1 => {
                if amount < 32 {
                    (value >> amount, value >> (amount - 1) & 1 != 0)
                } else if amount == 32 {
                    (0, value & N != 0)
                } else {
                    (0, false)
                }
            }
            2 => {
                if amount < 32 {
                    (
                        ((value as i32) >> amount) as u32,
                        (value as i32 >> (amount - 1)) & 1 != 0,
                    )
                } else {
                    (if value & N != 0 { 0xffff_ffff } else { 0 }, value & N != 0)
                }
            }
            _ => {
                let a = amount & 31;
                if a == 0 {
                    (value, value & N != 0)
                } else {
                    (value.rotate_right(a), value >> (a - 1) & 1 != 0)
                }
            }
        }
    }

    // ---- conditions ------------------------------------------------------

    fn cond_ok(&self, cond: u32) -> bool {
        let (n, z, c, v) = (
            self.flag(N),
            self.flag(Z),
            self.flag(C),
            self.flag(V),
        );
        match cond {
            0 => z,
            1 => !z,
            2 => c,
            3 => !c,
            4 => n,
            5 => !n,
            6 => v,
            7 => !v,
            8 => c && !z,
            9 => !c || z,
            10 => n == v,
            11 => n != v,
            12 => !z && n == v,
            13 => z || n != v,
            _ => true,
        }
    }

    // ---- exceptions ------------------------------------------------------

    fn exception(&mut self, vector: u32, mode: u32, lr: u32) {
        let old_cpsr = self.cpsr;
        self.set_mode(mode);
        // SPSR_mode = old CPSR, LR_mode = return address, I (and F for FIQ) set.
        let idx = Self::spsr_index(mode);
        let lr_idx = match mode {
            MODE_FIQ => 14,
            _ => 14,
        };
        if let Some(i) = idx {
            self.spsr[i] = old_cpsr;
        }
        self.r[lr_idx] = lr;
        self.cpsr = (self.cpsr & !T) | I;
        if mode == MODE_FIQ {
            self.cpsr |= F;
        }
        self.r[15] = vector;
        self.pipe_valid = false;
    }

    /// Take an IRQ (called by the machine when the interrupt line is asserted).
    pub fn irq(&mut self) {
        if self.cpsr & I != 0 {
            return;
        }
        let lr = self.r[15] + 4; // next instruction + 4
        self.exception(0x18, MODE_IRQ, lr);
    }

    // ---- one instruction --------------------------------------------------

    /// Execute one instruction (ARM or Thumb, from the T bit) and return a
    /// rough cycle count.
    pub fn step(&mut self, bus: &mut impl ArmBus) -> u32 {
        if self.halted {
            return 1;
        }
        if self.thumb() {
            self.step_thumb(bus)
        } else {
            self.step_arm(bus)
        }
    }

    fn step_arm(&mut self, bus: &mut impl ArmBus) -> u32 {
        let instr = self.prefetch(bus);
        self.r[15] = self.r[15].wrapping_add(4);
        let cond = instr >> 28;
        if cond != 14 && !self.cond_ok(cond) {
            return 1;
        }
        if cond == 15 {
            // ARMv4: condition 1111 is "never" (unpredictable on v4T).
            return 1;
        }
        self.exec_arm(bus, instr);
        1
    }

    fn exec_arm(&mut self, bus: &mut impl ArmBus, instr: u32) {
        // BX (ARMv4T): 0x012FFF1x — a data-processing encoding that is a
        // branch with state switch, not a TEQ.
        if instr & 0x0fff_fff0 == 0x012f_ff10 {
            let rm = (instr & 0xf) as usize;
            let target = self.reg(rm);
            self.bx(target);
            return;
        }
        let group = (instr >> 25) & 7;
        match group {
            0 | 1 => {
                // Bit 25 (I) is part of the group: 000 is data processing
                // with a register shift, 001 with an immediate. Both also
                // hold the multiply/swap/BX/MRS/MSR specials.
                let immediate = group == 1;
                if !immediate && (instr & 0x90) == 0x90 && (instr & 0x60) == 0 {
                    self.arm_multiply_swap(bus, instr);
                } else if !immediate && (instr & 0x90) == 0x90 && (instr & 0x60) != 0 {
                    // Halfword and signed byte data transfer (bits 7-4 = 1011
                    // with bit 5 set, or 11x1 with bit 4 set) — not data proc.
                    self.arm_halfword_transfer(bus, instr);
                } else if !immediate {
                    self.arm_data_proc(bus, instr, false);
                } else {
                    self.arm_data_proc(bus, instr, true);
                }
            }
            2 | 3 => self.arm_single_transfer(bus, instr),
            4 => self.arm_block_transfer(bus, instr),
            5 => self.arm_branch(bus, instr),
            6 => {
                // Coprocessor data transfer (LDC/STC): undefined on the GBA.
                self.undefined();
            }
            7 => {
                if instr & (1 << 24) != 0 {
                    self.arm_swi(bus, instr & 0x00ff_ffff);
                } else {
                    // Coprocessor (MRC/MCR/CDP): undefined on the GBA.
                    self.undefined();
                }
            }
            _ => self.undefined(),
        }
    }

    fn undefined(&mut self) {
        // Undefined instruction exception: vector 0x4, UND mode, LR = the
        // faulting instruction + 4 (the PC was already advanced past it).
        let lr = self.r[15];
        self.exception(0x4, MODE_UND, lr);
    }

    fn arm_swi(&mut self, bus: &mut impl ArmBus, comment: u32) {
        // A bus that knows the BIOS (the GBA) can emulate the call in place.
        if bus.swi(comment) {
            return;
        }
        // SWI: vector 0x8, SVC mode, LR = address after the SWI.
        let lr = self.r[15];
        self.exception(0x8, MODE_SVC, lr);
    }

    fn arm_branch(&mut self, _bus: &mut impl ArmBus, instr: u32) {
        let link = instr & (1 << 24) != 0;
        let off = ((instr << 8) as i32) >> 6; // sign-extend 24 bits, << 2
        if link {
            self.r[14] = self.r[15];
        }
        let target = (self.reg(15) as i32).wrapping_add(off) as u32;
        self.branch(target);
    }

    /// One ALU operation on operands, returning (result, carry_out,
    /// overflow) without touching the CPSR. `op` is the ARM data-processing
    /// opcode 0..=15.
    fn alu(op: u32, a: u32, b: u32, carry_in: u32) -> (u32, bool, bool) {
        match op {
            0x0 | 0x8 => (a & b, false, false),
            0x1 | 0x9 => (a ^ b, false, false),
            0xc => (a | b, false, false),
            0xd => (b, false, false),
            0xe => (a & !b, false, false),
            0xf => (!b, false, false),
            0x2 | 0xa => {
                // SUB / CMP: a - b
                let (r, c, v) = Self::sub_raw(a, b, 1);
                (r, c, v)
            }
            0x3 => {
                // RSB
                Self::sub_raw(b, a, 1)
            }
            0x4 | 0xb => {
                // ADD / CMN
                Self::add_raw(a, b, 0)
            }
            0x5 => Self::add_raw(a, b, carry_in),
            0x6 => Self::sub_raw(a, b, carry_in),
            0x7 => Self::sub_raw(b, a, carry_in),
            _ => (b, false, false),
        }
    }

    fn add_raw(a: u32, b: u32, carry_in: u32) -> (u32, bool, bool) {
        let sum = a as u64 + b as u64 + carry_in as u64;
        let r = sum as u32;
        let c = sum > 0xffff_ffff;
        let v = ((a ^ r) & (b ^ r) & N) != 0;
        (r, c, v)
    }

    fn sub_raw(a: u32, b: u32, carry_in: u32) -> (u32, bool, bool) {
        // a - b - (1 - carry_in)
        let diff = a as i64 - b as i64 - (1 - carry_in as i64);
        let r = diff as u32;
        let c = diff >= 0;
        let v = ((a ^ b) & (a ^ r) & N) != 0;
        (r, c, v)
    }

    fn arm_data_proc(&mut self, _bus: &mut impl ArmBus, instr: u32, immediate: bool) {
        // MRS / MSR share the data-processing opcode space.
        // MRS: 00010 R 00 1111 Rd 0000 0000 0000
        if !immediate && instr & 0x0fbf_0fff == 0x010f_0000 {
            let spsr = instr & (1 << 22) != 0;
            let rd = ((instr >> 12) & 0xf) as usize;
            let v = if spsr { self.get_spsr() } else { self.cpsr };
            if rd == 15 {
                // MRS to PC: NBA's SetReg writes state.r15 = v then its
                // trailing += 4 moves on, which in this core's fetch-pointer
                // model is a branch to (v - 4) for the vectors' +8 snapshot.
                self.branch(v.wrapping_sub(4));
            } else {
                self.r[rd] = v;
            }
            return;
        }
        // MSR: 00010 R 10 (mask) (field mask) 0000 0000 Rm  (register)
        //      00110 R 10 (mask) 1111 rot imm8          (immediate)
        let msr_imm = instr & 0x0fb0_f000 == 0x0320_f000;
        let msr_reg = instr & 0x0fb0_0ff0 == 0x0120_0000;
        if msr_imm || msr_reg {
            let spsr = instr & (1 << 22) != 0;
            let imm_form = instr & (1 << 25) != 0;
            let operand = if imm_form {
                let imm = instr & 0xff;
                let rot = ((instr >> 8) & 0xf) * 2;
                imm.rotate_right(rot)
            } else {
                let rm = (instr & 0xf) as usize;
                self.reg(rm)
            };
            let field_mask = (instr >> 16) & 0xf;
            let mut mask = 0u32;
            if field_mask & 1 != 0 {
                mask |= 0x0000_00ff; // control
            }
            if field_mask & 2 != 0 {
                mask |= 0x0000_ff00; // extension
            }
            if field_mask & 4 != 0 {
                mask |= 0x00ff_0000; // status
            }
            if field_mask & 8 != 0 {
                mask |= 0xff00_0000; // flags
            }
            // In User mode (and only then) the control, extension and status
            // bytes are read-only: only the flags byte can be written.
            if !spsr && self.mode() == MODE_USR {
                mask &= 0xff00_0000;
            }
            // A control-byte write in a privileged mode forces bit 4 of the
            // mode unless the new mode is User (0x10).
            let control_written = !spsr && self.mode() != MODE_USR && field_mask & 1 != 0;
            if spsr {
                // NBA: p_spsr->v = (GetSPSR().v & ~mask) | (op & mask), where
                // GetSPSR() already ORs in bit 4 on read — no forcing here.
                let cur = self.get_spsr();
                let v = (cur & !mask) | (operand & mask);
                if let Some(i) = Self::spsr_index(self.mode()) {
                    self.spsr[i] = v;
                }
            } else {
                // NBA: op |= 0x10 when the control byte is written, then the
                // masked replace (the switch uses the resulting mode field).
                let op = if control_written { operand | 0x10 } else { operand };
                let v = (self.cpsr & !mask) | (op & mask);
                self.write_cpsr(v);
            }
            return;
        }
        let opcode = (instr >> 21) & 0xf;
        let s = instr & (1 << 20) != 0;
        let rn = ((instr >> 16) & 0xf) as usize;
        let rd = ((instr >> 12) & 0xf) as usize;
        let carry_in = self.flag(C) as u32;

        let (operand2, shifter_carry) = if immediate {
            let imm = instr & 0xff;
            let rot = ((instr >> 8) & 0xf) * 2;
            let v = imm.rotate_right(rot);
            let c = if rot == 0 { carry_in != 0 } else { v & N != 0 };
            (v, c)
        } else if instr & (1 << 4) != 0 {
            let rm = (instr & 0xf) as usize;
            let shift_type = (instr >> 5) & 3;
            let rs = ((instr >> 8) & 0xf) as usize;
            // ARM7TDMI: a register-shifted operand reads the value register (Rm)
            // as PC+12 (NBA adds 4 before reading it), but the shift-amount
            // register (Rs) is read *before* that extra +4, so it sees PC+8.
            // Our r[15] at exec_arm entry is base+4 (step_arm already bumped it),
            // so Rm = r15+8, Rs = r15+4.
            let rm_val = if rm == 15 { self.r[15].wrapping_add(8) } else { self.r[rm] };
            let amount = if rs == 15 { self.r[15].wrapping_add(4) } else { self.r[rs] };
            self.shift_reg(rm_val, shift_type, amount & 0xff, carry_in != 0)
        } else {
            let rm = (instr & 0xf) as usize;
            let shift_type = (instr >> 5) & 3;
            let amount = (instr >> 7) & 0x1f;
            self.shift_imm(self.reg(rm), shift_type, amount, carry_in != 0)
        };

        // ARM7TDMI: a register-shifted operand makes every PC read in the
        // instruction (Rn included) see +12 instead of +8.
        let a = if rn == 15 && !immediate && instr & (1 << 4) != 0 {
            self.r[15].wrapping_add(8)
        } else {
            self.reg(rn)
        };
        let (result, carry_out, overflow) = Self::alu(opcode, a, operand2, carry_in);
        let logical = matches!(opcode, 0x0 | 0x1 | 0x8 | 0x9 | 0xc | 0xd | 0xe | 0xf);

        // TST/TEQ/CMP/CMN always set the flags; other ops only with S.
        let set_flags = s || matches!(opcode, 0x8..=0xb);
        if set_flags {
            self.set_nz(result);
            if logical {
                self.set_c(shifter_carry);
            } else {
                self.set_c(carry_out);
                self.set_v(overflow);
            }
        }

        if matches!(opcode, 0x8..=0xb) {
            if s && rd == 15 {
                // CMP/CMN/TST/TEQ writing the PC and with S set restore the
                // CPSR from SPSR (mode switch with SPSR_<mode>).
                let spsr = self.get_spsr();
                self.write_cpsr(spsr);
            }
            return; // compare only: no writeback
        }
        if rd == 15 {
            if s {
                // Data-processing with rd=15 and S: restore CPSR from SPSR
                // and branch to the result (exception return).
                let spsr = self.get_spsr();
                self.write_cpsr(spsr);
            }
            self.branch(result);
            return;
        }
        self.r[rd] = result;
    }

    /// ARMv4 halfword and signed byte transfer: 000 P U I W L Rn Rd
    /// offset_hi 1 S H 1 offset_lo, i.e. bits 7 and 4 set and bit 5 clear.
    fn arm_halfword_transfer(&mut self, bus: &mut impl ArmBus, instr: u32) {
        let p = instr & (1 << 24) != 0;
        let u = instr & (1 << 23) != 0;
        let i = instr & (1 << 22) != 0;
        let w = instr & (1 << 21) != 0;
        let l = instr & (1 << 20) != 0;
        let rn = ((instr >> 16) & 0xf) as usize;
        let rd = ((instr >> 12) & 0xf) as usize;
        let sh = (instr >> 5) & 3;
        let offset = if i {
            (((instr >> 8) & 0xf) << 4) | (instr & 0xf)
        } else {
            // The register offset is the whole Rm (not masked to 8 bits).
            self.reg((instr & 0xf) as usize)
        };
        let base = self.reg(rn);
        let addr = if u { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let use_addr = if p { addr } else { base };
        if l {
            let value = match sh {
                1 => {
                    let v = bus.read16(use_addr) as u32;
                    // Misaligned LDRH rotates right by 8.
                    if use_addr & 1 != 0 { v.rotate_right(8) } else { v }
                }
                2 => bus.read8(use_addr) as i8 as i32 as u32,   // LDRSB
                3 => {
                    // Misaligned LDRSH reads the halfword at the address,
                    // rotates it right by 8 and sign-extends the low byte.
                    if use_addr & 1 != 0 {
                        let v = (bus.read16(use_addr) as u32).rotate_right(8);
                        (v as u8 as i8) as i32 as u32
                    } else {
                        bus.read16(use_addr) as i16 as i32 as u32
                    }
                } // LDRSH
                _ => return, // SWP-ish, handled elsewhere
            };
            if !p || w {
                if rn == 15 {
                    // Writeback to PC: NBA's SetReg(base, GetReg(base)+offset)
                    // re-reads R15 after its += 4, landing 4 bytes past the
                    // architectural address in our fetch-pointer model.
                    self.branch(addr.wrapping_add(4));
                } else {
                    self.r[rn] = addr;
                }
            }
            if rd != 15 {
                self.r[rd] = value;
            } else {
                self.branch(value);
            }
        } else {
            let value = self.reg(rd);
            match sh {
                1 => bus.write16(use_addr, value as u16),
                2 => bus.write8(use_addr, value as u8),
                _ => return,
            }
            if !p || w {
                if rn == 15 {
                    self.branch(addr.wrapping_add(4));
                } else {
                    self.r[rn] = addr;
                }
            }
        }
    }

    /// Booth sign-extension factor: (s32)(v << sh) >> sh, as a u32 bit pattern.
    fn booth_factor(v: u32, sh: u32) -> u32 {
        (v.wrapping_shl(sh) as i32 >> sh) as u32
    }

    /// Whether the multiply tick loop ran to completion (NBA's TickMultiply:
    /// it stops early when the remaining multiplier is all-zero or, for the
    /// signed variant, all-ones; it is "full" only if the mask ran off).
    fn tick_full(multiplier: u32, signed: bool) -> bool {
        let mut mask: u32 = 0xffff_ff00;
        let mut m = multiplier;
        loop {
            m &= mask;
            if m == 0 {
                break;
            }
            if signed && m == mask {
                break;
            }
            mask = mask.wrapping_shl(8);
            if mask == 0 {
                break;
            }
        }
        mask == 0
    }

    /// Carry for a short (32-bit) multiply/logical-add, NBA model:
    /// full ticks use the simple top-bits rule, otherwise the carry-save
    /// Booth loop.
    fn multiply_carry_short(lhs: u32, rhs: u32, accum: u32) -> bool {
        if Self::tick_full(rhs, true) {
            (rhs >> 30) == 2
        } else {
            Self::multiply_carry_lo(lhs, rhs, accum)
        }
    }

    /// Carry for a long multiply: full ticks use the Hi reduction, otherwise
    /// the Lo carry-save loop on the low half.
    fn multiply_carry_long(
        lhs: u32,
        rhs: u32,
        accum_hi: u32,
        accum_lo: u32,
        signed: bool,
    ) -> bool {
        if Self::tick_full(rhs, signed) {
            Self::multiply_carry_hi(lhs, rhs, accum_hi, signed)
        } else {
            Self::multiply_carry_lo(lhs, rhs, accum_lo)
        }
    }

    /// NBA MultiplyCarryLo: bit 31 of the carry-save adder's final carry.
    fn multiply_carry_lo(multiplicand_in: u32, multiplier: u32, mut accum: u32) -> bool {
        let multiplicand = multiplicand_in | 1;
        let mut booth = Self::booth_factor(multiplier, 31);
        let mut carry = multiplicand.wrapping_mul(booth);
        let mut sum = carry.wrapping_add(accum);
        let mut shift: i32 = 29;
        loop {
            for _ in 0..4 {
                let next = if shift >= 0 {
                    Self::booth_factor(multiplier, shift as u32)
                } else {
                    Self::booth_factor(multiplier, 0)
                };
                let factor = next.wrapping_sub(booth);
                booth = next;
                let addend = multiplicand.wrapping_mul(factor);
                accum ^= carry ^ addend;
                sum = sum.wrapping_add(addend);
                carry = sum.wrapping_sub(accum);
                shift -= 2;
            }
            if booth == multiplier {
                break;
            }
        }
        carry >> 31 != 0
    }

    /// NBA MultiplyCarryHi: only the last three Booth iterations matter.
    fn multiply_carry_hi(multiplicand_in: u32, multiplier_in: u32, accum_hi: u32, signed: bool) -> bool {
        let (mut multiplicand, multiplier) = if signed {
            (
                (multiplicand_in as i32 >> 6) as u32,
                (multiplier_in as i32 >> 26) as u32,
            )
        } else {
            (multiplicand_in >> 6, multiplier_in >> 26)
        };
        multiplicand |= 1;
        let carry = (!accum_hi) & 0x2000_0000;
        let mut accum = accum_hi.wrapping_sub(0x0800_0000);
        let booth0 = Self::booth_factor(multiplier, 27);
        let booth1 = Self::booth_factor(multiplier, 29);
        let booth2 = Self::booth_factor(multiplier, 31);
        let factor0 = multiplier.wrapping_sub(booth0);
        let factor1 = booth0.wrapping_sub(booth1);
        let factor2 = booth1.wrapping_sub(booth2);
        let addend = multiplicand.wrapping_mul(factor2);
        accum = accum.wrapping_sub(addend & 0x1000_0000);
        let addend = multiplicand.wrapping_mul(factor1);
        accum = accum.wrapping_sub(addend & 0x4000_0000);
        let mut sum = accum.wrapping_add(addend & 0x2000_0000);
        accum = accum.wrapping_sub(carry);
        let addend = multiplicand.wrapping_mul(factor0);
        sum = sum.wrapping_add(addend & 0x4000_0000);
        (sum ^ accum) >> 31 != 0
    }

    fn arm_multiply_swap(&mut self, bus: &mut impl ArmBus, instr: u32) {
        if instr & (1 << 24) != 0 {
            // Swap.
            let byte = instr & (1 << 22) != 0;
            let rn = ((instr >> 16) & 0xf) as usize;
            let rd = ((instr >> 12) & 0xf) as usize;
            let rm = (instr & 0xf) as usize;
            // NBA's swap adds 4 to r15 before reading its operands, so R15
            // reads as PC+12.
            let pc12 = self.r[15].wrapping_add(8);
            let addr = if rn == 15 { pc12 } else { self.reg(rn) };
            let value = if byte {
                bus.read8(addr) as u32
            } else {
                // A misaligned SWP reads the aligned word rotated right by
                // 8 * (addr & 3); the store still lands at the aligned address.
                let v = bus.read32(addr & !3);
                v.rotate_right((addr & 3) * 8)
            };
            let src = if rm == 15 { pc12 } else { self.reg(rm) };
            if byte {
                bus.write8(addr, src as u8);
            } else {
                bus.write32(addr & !3, src);
            }
            // Rd is written last (with the original memory value); a PC
            // destination branches.
            if rd == 15 {
                self.branch(value);
            } else {
                self.r[rd] = value;
            }
        } else if instr & 0x0f00_00f0 == 0x0000_0090 {
            // MUL/MLA/UMULL/UMLAL/SMULL/SMLAL: bits 27-24 = 0, bits 7-4 = 1001
            // (bit 23 picks long, bit 22 signed, bit 21 accumulate).
            // Multiply / multiply-long.
            let a = ((instr >> 21) & 1) != 0; // accumulate
            let s = instr & (1 << 20) != 0;
            let rd = ((instr >> 16) & 0xf) as usize;
            let rn = ((instr >> 12) & 0xf) as usize;
            let rs = ((instr >> 8) & 0xf) as usize;
            let rm = (instr & 0xf) as usize;
            let signed = instr & (1 << 22) != 0;
            let long = instr & (1 << 23) != 0;
            // NBA reads every operand (including the accumulate) after its
            // r15 += 4 through GetReg, so R15 reads as PC+12.
            // NBA reads every multiply operand after its r15 += 4, i.e. R15
            // reads as instruction+12. Our fetch pointer was already bumped
            // by step_arm, so reg() gives +8; add the extra 4 here.
            let lhs_v = if rm == 15 { self.r[15].wrapping_add(8) } else { self.reg(rm) };
            let rhs_v = if rs == 15 { self.r[15].wrapping_add(8) } else { self.reg(rs) };
            let acc_v = if a {
                if rn == 15 { self.r[15].wrapping_add(8) } else { self.reg(rn) }
            } else { 0 };
            let acc_hi_v = if a && long {
                if rd == 15 { self.r[15].wrapping_add(8) } else { self.reg(rd) }
            } else { 0 };
            if long {
                let (lo, hi) = if signed {
                    let prod = (lhs_v as i32 as i64) * (rhs_v as i32 as i64);
                    (prod as u64, (prod >> 32) as u32)
                } else {
                    let prod = (lhs_v as u64) * (rhs_v as u64);
                    (prod & 0xffff_ffff, (prod >> 32) as u32)
                };
                let lo32 = lo as u32;
                // RdHi is bits 19-16 (here `rd`), RdLo is bits 15-12 (`rn`).
                let (acc_lo, acc_hi) = if a {
                    let sum = lo32 as u64 + acc_v as u64;
                    (sum as u32, hi.wrapping_add(acc_hi_v).wrapping_add((sum >> 32) as u32))
                } else {
                    (lo32, hi)
                };
                self.set_reg(rn, acc_lo);
                if s {
                    // Long multiplies: N = bit 63 (RdHi bit 31), Z = the whole
                    // 64-bit result is zero, C from the Booth carry model.
                    self.set_flag(N, acc_hi & N != 0);
                    self.set_flag(Z, acc_lo == 0 && acc_hi == 0);
                    self.set_flag(C, Self::multiply_carry_long(lhs_v, rhs_v, acc_hi_v, acc_v, signed));
                }
                self.set_reg(rd, acc_hi);
            } else {
                let prod = lhs_v.wrapping_mul(rhs_v);
                let res = if a { prod.wrapping_add(acc_v) } else { prod };
                if s {
                    self.set_nz(res);
                    self.set_flag(C, Self::multiply_carry_short(lhs_v, rhs_v, acc_v));
                }
                self.set_reg(rd, res);
            }
        } else {
            // Not actually multiply/swap: it is a data processing register-shift.
            self.arm_data_proc(bus, instr, false);
        }
    }

    fn arm_single_transfer(&mut self, bus: &mut impl ArmBus, instr: u32) {
        let i_bit = instr & (1 << 25) != 0; // register offset
        let p = instr & (1 << 24) != 0; // pre-index
        let u = instr & (1 << 23) != 0; // add
        let b = instr & (1 << 22) != 0; // byte
        let w = instr & (1 << 21) != 0; // write-back
        let l = instr & (1 << 20) != 0; // load
        let rn = ((instr >> 16) & 0xf) as usize;
        let rd = ((instr >> 12) & 0xf) as usize;
        let offset = if i_bit {
            let rm = (instr & 0xf) as usize;
            let shift_type = (instr >> 5) & 3;
            let amount = (instr >> 7) & 0x1f;
            self.shift_imm(self.reg(rm), shift_type, amount, self.flag(C)).0
        } else {
            instr & 0xfff
        };
        // NBA reads the base (GetReg) *before* its r15 += 4, so Rn=R15 sees
        // PC+8; the writeback SetReg(base, GetReg(base)+offset) then runs
        // after r15 += 4 was *not* applied to GetReg... in fact NBA does it
        // after `state.r15 += 4` for transfers? No: ARM_SingleDataTransfer
        // adds 4 before the transfer, but the writeback uses GetReg(base)
        // again, which re-reads state.r15 = old+4, giving +12 semantics.
        // The vectors show the writeback lands at arch(base+8+offset), i.e.
        // internal fetch pointer (base+offset): use_addr as computed here.
        let base = self.reg(rn);
        let addr = if u { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let use_addr = if p { addr } else { base };
        if l {
            let value = if b {
                bus.read8(use_addr) as u32
            } else {
                // Unaligned LDR rotates by the byte offset.
                bus.read32(use_addr & !3).rotate_right((use_addr & 3) * 8)
            };
            if !p || w {
                // Writeback: NBA's SetReg(base, GetReg(base)+offset) re-reads
                // R15 after its += 4, so an Rn=R15 writeback lands 4 bytes
                // past the architectural address in our fetch-pointer model.
                if rn == 15 {
                    self.branch(addr.wrapping_add(4));
                } else {
                    self.r[rn] = addr;
                }
            }
            self.set_reg(rd, value);
        } else {
            // ARM7TDMI stores PC+12 when writing R15.
            let value = if rd == 15 { self.r[15].wrapping_add(8) } else { self.reg(rd) };
            if b {
                bus.write8(use_addr, value as u8);
            } else {
                // Raw address: the bus aligns and rotates (a misaligned store
                // rotates its value right by the byte offset on an ARM7TDMI,
                // and the 8-bit save bus keeps only the low byte).
                bus.write32(use_addr, value);
            }
            if !p || w {
                if rn == 15 {
                    self.branch(addr.wrapping_add(4));
                } else {
                    self.r[rn] = addr;
                }
            }
        }
    }

    fn arm_block_transfer(&mut self, bus: &mut impl ArmBus, instr: u32) {
        let p = instr & (1 << 24) != 0; // pre
        let u = instr & (1 << 23) != 0; // up
        let s = instr & (1 << 22) != 0; // PSR / user bank
        let w = instr & (1 << 21) != 0; // write-back
        let l = instr & (1 << 20) != 0; // load
        let rn = ((instr >> 16) & 0xf) as usize;
        let list = instr & 0xffff;
        let empty = list == 0;
        // On the GBA an empty rlist still moves one register (PC) and writes
        // the base back as if all 16 registers were transferred (0x40).
        let list = if empty { 1 << 15 } else { list };
        let count = if empty { 16 } else { list.count_ones() };
        let base = self.reg(rn);
        let n = count * 4;
        // Start address by addressing mode: IA = base, IB = base+4,
        // DA = base-4n+4, DB = base-4n.
        let start = match (p, u) {
            (false, true) => base,
            (true, true) => base.wrapping_add(4),
            (false, false) => base.wrapping_sub(n).wrapping_add(4),
            (true, false) => base.wrapping_sub(n),
        };
        let start = start & !3;
        // Base for writeback: pre-up: base + 4*n; pre-down: base - 4*n;
        // post-up: base + 4*n; post-down: base - 4*n.
        let new_base = if u {
            base.wrapping_add(count * 4)
        } else {
            base.wrapping_sub(count * 4)
        };

        // The loaded value of the base register is not used for the address
        // calculations on ARMv4 (store-unchanged). We read/write in order.
        let mut cur = start;
        // For user-bank transfers (S set), do the access in the user bank.
        // LDM with S set and PC in the list is an exception return (CPSR =
        // SPSR, normal bank). Otherwise S means "access the User bank":
        // LDM^ loads User registers, STM^ stores them.
        let user_bank = s && (if l { list & (1 << 15) == 0 } else { true });
        if user_bank {
            // Save visible, load user bank for the transfer.
            self.enter_user_bank();
        }
        if l {
            // NBA order: at the first slot the writeback is applied, then
            // each register (including the base, if listed) is overwritten
            // with its loaded value.
            let mut first_done = false;
            for reg in 0..16 {
                if list & (1 << reg) != 0 {
                    let v = bus.read32(cur & !3);
                    cur = cur.wrapping_add(4);
                    if w && !first_done && rn != 15 {
                        self.r[rn] = new_base;
                    }
                    first_done = true;
                    if reg == 15 {
                        if s {
                            // Return from exception: CPSR = SPSR.
                            let spsr = self.get_spsr();
                            self.write_cpsr(spsr);
                        }
                        self.branch(v);
                    } else {
                        self.r[reg] = v;
                    }
                }
            }
            if w && !first_done && rn != 15 {
                self.r[rn] = new_base;
            }
            if w && rn == 15 {
                self.branch(new_base.wrapping_add(4));
            }
            if user_bank {
                self.leave_user_bank();
            }
        } else {
            // ARMv4 STM with the base in the list: stores the OLD base when
            // it is the first (lowest) entry, otherwise the NEW base.
            let base_in_list = list & (1 << rn) != 0;
            let first_in_list = base_in_list && (list & ((1 << rn) - 1)) == 0;
            for reg in 0..16 {
                if list & (1 << reg) != 0 {
                    // STM stores PC+12 when the list contains R15.
                    let v = if reg == 15 {
                        self.r[15].wrapping_add(8)
                    } else if reg == rn && base_in_list && !first_in_list && w {
                        new_base
                    } else {
                        self.reg(reg)
                    };
                    bus.write32(cur & !3, v);
                    cur = cur.wrapping_add(4);
                }
            }
            if w {
                // NBA does the writeback inside the loop, i.e. while switched
                // to the User bank for an STM^ — so it lands in the user bank,
                // not in the mode's own bank.
                self.r[rn] = new_base;
            }
            if user_bank {
                self.leave_user_bank();
            }
        }
    }

    // ---- Thumb ----------------------------------------------------------

    fn step_thumb(&mut self, bus: &mut impl ArmBus) -> u32 {
        let instr = self.prefetch(bus);
        self.r[15] = self.r[15].wrapping_add(2);
        self.exec_thumb(bus, instr);
        1
    }

    fn exec_thumb(&mut self, bus: &mut impl ArmBus, instr: u32) {
        match instr >> 12 {
            0x0 | 0x1 => {
                // Format 1 is bits 15-11 = 000xx (LSL/LSR/ASR by imm5);
                // Format 2 (add/sub) is bits 15-11 = 00011.
                if (instr >> 11) & 3 != 3 {
                    // Format 1: move shifted register (LSL/LSR/ASR #imm5)
                    let sh = (instr >> 11) & 3;
                    let amount = (instr >> 6) & 0x1f;
                    let rs = ((instr >> 3) & 7) as usize;
                    let rd = (instr & 7) as usize;
                    let (v, c) = self.shift_imm(self.r[rs], sh, amount, self.flag(C));
                    self.r[rd] = v;
                    self.set_nz(v);
                    self.set_c(c);
                } else {
                    // Format 2: ADD/SUB register or imm3
                    let imm = instr & (1 << 10) != 0;
                    let sub = instr & (1 << 9) != 0;
                    let rn = ((instr >> 6) & 7) as usize;
                    let rs = ((instr >> 3) & 7) as usize;
                    let rd = (instr & 7) as usize;
                    let b = if imm { rn as u32 } else { self.r[rn] };
                    let a = self.r[rs];
                    let res = if sub { self.sub_flags(a, b, 1) } else { self.add_flags(a, b, 0) };
                    self.r[rd] = res;
                }
            }
            0x2 | 0x3 => {
                // Format 3: MOV/CMP/ADD/SUB immediate 8
                let op = (instr >> 11) & 3;
                let rd = ((instr >> 8) & 7) as usize;
                let imm = instr & 0xff;
                match op {
                    0 => {
                        self.r[rd] = imm;
                        self.set_nz(imm);
                    }
                    1 => {
                        self.sub_flags(self.r[rd], imm, 1);
                    }
                    2 => {
                        let r = self.add_flags(self.r[rd], imm, 0);
                        self.r[rd] = r;
                    }
                    _ => {
                        let r = self.sub_flags(self.r[rd], imm, 1);
                        self.r[rd] = r;
                    }
                }
            }
            0x4 => {
                match (instr >> 10) & 0x3f {
                    0x10 => {
                        // Format 4: ALU operations
                    // Format 4: ALU operations
                    let op = (instr >> 6) & 0xf;
                    let rs = ((instr >> 3) & 7) as usize;
                    let rd = (instr & 7) as usize;
                    let a = self.r[rd];
                    let b = self.r[rs];
                    let c_in = self.flag(C) as u32;
                    match op {
                        0 => {
                            let v = a & b;
                            self.r[rd] = v;
                            self.set_nz(v);
                        }
                        1 => {
                            let v = a ^ b;
                            self.r[rd] = v;
                            self.set_nz(v);
                        }
                        2 => {
                            let (v, c) = self.shift_reg(a, 0, b & 0xff, self.flag(C));
                            self.r[rd] = v;
                            self.set_nz(v);
                            self.set_c(c);
                        }
                        3 => {
                            let (v, c) = self.shift_reg(a, 1, b & 0xff, self.flag(C));
                            self.r[rd] = v;
                            self.set_nz(v);
                            self.set_c(c);
                        }
                        4 => {
                            let (v, c) = self.shift_reg(a, 2, b & 0xff, self.flag(C));
                            self.r[rd] = v;
                            self.set_nz(v);
                            self.set_c(c);
                        }
                        5 => {
                            let res = self.add_flags(a, b, c_in);
                            self.r[rd] = res;
                        }
                        6 => {
                            let res = self.sub_flags(a, b, c_in);
                            self.r[rd] = res;
                        }
                        7 => {
                            let (v, c) = self.shift_reg(a, 3, b & 0xff, self.flag(C));
                            self.r[rd] = v;
                            self.set_nz(v);
                            self.set_c(c);
                        }
                        8 => {
                            let v = a & b;
                            self.set_nz(v);
                        }
                        9 => {
                            let res = self.sub_flags(0, b, 1);
                            self.r[rd] = res;
                        }
                        10 => {
                            self.sub_flags(a, b, 1);
                        }
                        11 => {
                            self.add_flags(a, b, 0);
                        }
                        12 => {
                            let v = a | b;
                            self.r[rd] = v;
                            self.set_nz(v);
                        }
                        13 => {
                            // NBA Thumb MUL: lhs is the src field (rs), rhs is
                            // the dst field (rd); C comes from the Booth carry
                            // model on that ordering.
                            let v = a.wrapping_mul(b);
                            self.r[rd] = v;
                            self.set_nz(v);
                            self.set_flag(C, Self::multiply_carry_short(b, a, 0));
                        }
                        14 => {
                            let v = a & !b;
                            self.r[rd] = v;
                            self.set_nz(v);
                        }
                        _ => {
                            let v = !b;
                            self.r[rd] = v;
                            self.set_nz(v);
                        }
                    }
                    }
                    0x11 => {
                        // Format 5: hi register operations / BX
                    // Format 5: hi register operations / BX (bits 15-10 = 010001)
                    let op = (instr >> 8) & 3;
                    let h1 = (instr >> 7) & 1;
                    let h2 = (instr >> 6) & 1;
                    let rs = (((instr >> 3) & 7) | (h2 << 3)) as usize;
                    let rd = (((instr & 7) | (h1 << 3)) as usize).min(15);
                    match op {
                        0 => {
                            let v = self.reg(rd).wrapping_add(self.reg(rs));
                            if rd == 15 {
                                self.branch(v);
                            } else {
                                self.r[rd] = v;
                            }
                        }
                        1 => {
                            self.sub_flags(self.reg(rd), self.reg(rs), 1);
                        }
                        2 => {
                            let v = self.reg(rs);
                            if rd == 15 {
                                self.branch(v);
                            } else {
                                self.r[rd] = v;
                            }
                        }
                        _ => {
                            let target = self.reg(rs);
                            self.bx(target);
                        }
                    }
                    }
                    _ => {
                        // Format 6: PC-relative load (01001)
                    // Format 6: PC-relative load (bits 15-11 = 01001)
                    let rd = ((instr >> 8) & 7) as usize;
                    let addr = (self.reg(15) & !3).wrapping_add((instr & 0xff) * 4);
                    self.r[rd] = bus.read32(addr);
                    }
                }
            }
            0x5 => {
                // Format 8: load/store with register offset
                let rm = ((instr >> 6) & 7) as usize;
                let rb = ((instr >> 3) & 7) as usize;
                let rd = (instr & 7) as usize;
                let op = (instr >> 9) & 7;
                let addr = self.r[rb].wrapping_add(self.r[rm]);
                match op {
                    0 => {
                        // STR (raw address; the bus aligns and rotates)
                        bus.write32(addr, self.r[rd]);
                    }
                    1 => {
                        // STRH
                        bus.write16(addr, self.r[rd] as u16);
                    }
                    2 => {
                        // STRB
                        bus.write8(addr, self.r[rd] as u8);
                    }
                    3 => {
                        // LDSB (sign-extend)
                        self.r[rd] = bus.read8(addr) as i8 as i32 as u32;
                    }
                    4 => {
                        // LDR: misaligned word loads rotate right by 8*(addr&3).
                        let mut v = bus.read32(addr & !3);
                        if (addr & 3) != 0 { v = v.rotate_right((addr & 3) * 8); }
                        self.r[rd] = v;
                    }
                    5 => {
                        // LDRH: bit0 misalignment rotates right by 8.
                        let v = bus.read16(addr) as u32;
                        self.r[rd] = if addr & 1 != 0 { v.rotate_right(8) } else { v };
                    }
                    6 => {
                        // LDRB
                        self.r[rd] = bus.read8(addr) as u32;
                    }
                    _ => {
                        // LDSH: misaligned reads the halfword, rotates right
                        // by 8 and sign-extends the low byte.
                        if addr & 1 != 0 {
                            let v = (bus.read16(addr) as u32).rotate_right(8);
                            self.r[rd] = (v as u8 as i8) as i32 as u32;
                        } else {
                            self.r[rd] = bus.read16(addr) as i16 as i32 as u32;
                        }
                    }
                }
            }
            0x6 | 0x7 => {
                // Format 9: load/store with immediate offset
                let byte = instr & (1 << 12) != 0;
                let load = instr & (1 << 11) != 0;
                let imm5 = (instr >> 6) & 0x1f;
                let rb = ((instr >> 3) & 7) as usize;
                let rd = (instr & 7) as usize;
                let off = if byte { imm5 } else { imm5 * 4 };
                let addr = self.r[rb].wrapping_add(off);
                if load {
                    self.r[rd] = if byte {
                        bus.read8(addr) as u32
                    } else {
                        // Thumb word load: misaligned reads rotate right.
                        let mut v = bus.read32(addr & !3);
                        if (addr & 3) != 0 { v = v.rotate_right((addr & 3) * 8); }
                        v
                    };
                } else if byte {
                    bus.write8(addr, self.r[rd] as u8);
                } else {
                    bus.write32(addr, self.r[rd]);
                }
            }
            0x8 => {
                // Format 10: load/store halfword
                let load = instr & (1 << 11) != 0;
                let imm5 = (instr >> 6) & 0x1f;
                let rb = ((instr >> 3) & 7) as usize;
                let rd = (instr & 7) as usize;
                let addr = self.r[rb].wrapping_add(imm5 * 2);
                if load {
                    let v = bus.read16(addr) as u32;
                    // Thumb halfword load: bit0 misalignment rotates right by 8.
                    self.r[rd] = if addr & 1 != 0 { v.rotate_right(8) } else { v };
                } else {
                    bus.write16(addr, self.r[rd] as u16);
                }
            }
            0x9 => {
                // Format 11: SP-relative load/store
                let load = instr & (1 << 11) != 0;
                let rd = ((instr >> 8) & 7) as usize;
                let addr = self.r[13].wrapping_add((instr & 0xff) * 4);
                if load {
                    let mut v = bus.read32(addr & !3);
                    if (addr & 3) != 0 { v = v.rotate_right((addr & 3) * 8); }
                    self.r[rd] = v;
                } else {
                    bus.write32(addr, self.r[rd]);
                }
            }
            0xa => {
                // Format 12: load address (PC or SP relative)
                let sp = instr & (1 << 11) != 0;
                let rd = ((instr >> 8) & 7) as usize;
                let base = if sp { self.r[13] } else { self.reg(15) & !3 };
                self.r[rd] = base.wrapping_add((instr & 0xff) * 4);
            }
            0xb => {
                if instr & 0x0600 == 0x0400 {
                    // Format 14: PUSH / POP
                    let pop = instr & (1 << 11) != 0;
                    let extra = instr & (1 << 8) != 0;
                    let mut addr = self.r[13];
                    if pop {
                        for reg in 0..8 {
                            if instr & (1 << reg) != 0 {
                                self.r[reg] = bus.read32(addr & !3);
                                addr = addr.wrapping_add(4);
                            }
                        }
                        if extra {
                            let v = bus.read32(addr & !3);
                            addr = addr.wrapping_add(4);
                            self.branch(v);
                        }
                        self.r[13] = addr;
                    } else {
                        let count = (instr & 0xff).count_ones() + extra as u32;
                        let base = self.r[13].wrapping_sub(count * 4);
                        addr = base;
                        for reg in 0..8 {
                            if instr & (1 << reg) != 0 {
                                bus.write32(addr & !3, self.r[reg]);
                                addr = addr.wrapping_add(4);
                            }
                        }
                        if extra {
                            bus.write32(addr & !3, self.r[14]);
                            addr = addr.wrapping_add(4);
                        }
                        self.r[13] = base;
                        let _ = addr;
                    }
                } else {
                    // Format 13: add offset to SP
                    let imm7 = instr & 0x7f;
                    if instr & (1 << 7) != 0 {
                        self.r[13] = self.r[13].wrapping_sub(imm7 * 4);
                    } else {
                        self.r[13] = self.r[13].wrapping_add(imm7 * 4);
                    }
                }
            }
            0xc => {
                // Format 15: LDMIA / STMIA
                let load = instr & (1 << 11) != 0;
                let rb = ((instr >> 8) & 7) as usize;
                let rlist = instr & 0xff;
                let mut addr = self.r[rb];
                if rlist == 0 {
                    // ARMv4: empty list transfers PC and advances Rb by 0x40.
                    if load {
                        let v = bus.read32(addr & !3);
                        self.r[rb] = self.r[rb].wrapping_add(0x40);
                        self.branch(v);
                    } else {
                        // Thumb STM of PC stores the instruction address + 6.
                        bus.write32(addr & !3, self.r[15].wrapping_add(4));
                        self.r[rb] = self.r[rb].wrapping_add(0x40);
                    }
                    return;
                }
                if load {
                    let mut new_rb = None;
                    for reg in 0..8 {
                        if rlist & (1 << reg) != 0 {
                            let v = bus.read32(addr & !3);
                            addr = addr.wrapping_add(4);
                            if reg == rb {
                                new_rb = Some(v);
                            } else {
                                self.r[reg] = v;
                            }
                        }
                    }
                    self.r[rb] = new_rb.unwrap_or(addr);
                } else {
                    // Same ARMv4 base-in-rlist rule as ARM STM: the OLD base
                    // if it's the first entry, else the NEW base.
                    let new_base = self.r[rb].wrapping_add(rlist.count_ones() * 4);
                    let base_in_list = rlist & (1 << rb) != 0;
                    let first_in_list = base_in_list && (rlist & ((1 << rb) - 1)) == 0;
                    for reg in 0..8 {
                        if rlist & (1 << reg) != 0 {
                            let v = if reg == rb && base_in_list && !first_in_list {
                                new_base
                            } else {
                                self.r[reg]
                            };
                            bus.write32(addr & !3, v);
                            addr = addr.wrapping_add(4);
                        }
                    }
                    self.r[rb] = new_base;
                }
            }
            0xd => {
                if instr & 0x0f00 == 0x0f00 {
                    // Format 17: SWI
                    let comment = instr & 0xff;
                    if bus.swi(comment) {
                        return;
                    }
                    let lr = self.r[15];
                    self.exception(0x8, MODE_SVC, lr);
                } else {
                    // Format 16: conditional branch
                    let cond = (instr >> 8) & 0xf;
                    if self.cond_ok(cond) {
                        let off = (((instr & 0xff) as i32) << 24) >> 23;
                        let target = (self.r[15].wrapping_add(2) as i32).wrapping_add(off) as u32;
                        self.branch(target);
                    }
                }
            }
            0xe => {
                // Format 18: unconditional branch
                let off = (((instr & 0x7ff) as i32) << 21) >> 20;
                let target = (self.r[15].wrapping_add(2) as i32).wrapping_add(off) as u32;
                self.branch(target);
            }
            0xf => {
                // Format 19: long branch with link
                if instr & (1 << 11) == 0 {
                    // Prefix: H=0 — LR = PC+2 + offset.
                    let off = (((instr & 0x7ff) as i32) << 21) >> 9;
                    self.r[14] = (self.r[15].wrapping_add(2) as i32).wrapping_add(off) as u32;
                } else {
                    // Suffix: H=1 — LR = next instruction | 1, branch.
                    let off = (instr & 0x7ff) << 1;
                    let target = self.r[14].wrapping_add(off);
                    self.r[14] = self.r[15] | 1;
                    self.r[15] = target & !1;
                    self.pipe_valid = false;
                }
            }
            _ => self.undefined(),
        }
    }

    fn bx(&mut self, target: u32) {
        // ARM7TDMI keeps bit 1 of the target: the fetch masks it, and the
        // architectural R15 the vectors compare is target & !1 (+ bias).
        if target & 1 != 0 {
            self.cpsr |= T;
        } else {
            self.cpsr &= !T;
        }
        self.r[15] = target & !1;
        self.pipe_valid = false;
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    struct FlatBus {
        mem: Vec<u8>,
        base: u32,
    }
    impl FlatBus {
        fn new(base: u32, words: &[u32]) -> Self {
            let mut mem = vec![0u8; words.len() * 4 + 64];
            for (i, w) in words.iter().enumerate() {
                mem[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            Self { mem, base }
        }
        fn write16_at(&mut self, i: usize, v: u16) {
            self.mem[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
    impl ArmBus for FlatBus {
        fn read8(&mut self, a: u32) -> u8 {
            let i = a.wrapping_sub(self.base) as usize;
            self.mem.get(i).copied().unwrap_or(0)
        }
        fn read16(&mut self, a: u32) -> u16 {
            u16::from_le_bytes([self.read8(a), self.read8(a + 1)])
        }
        fn read32(&mut self, a: u32) -> u32 {
            u32::from_le_bytes([
                self.read8(a),
                self.read8(a + 1),
                self.read8(a + 2),
                self.read8(a + 3),
            ])
        }
        fn write8(&mut self, a: u32, v: u8) {
            let i = a.wrapping_sub(self.base) as usize;
            if let Some(b) = self.mem.get_mut(i) {
                *b = v;
            }
        }
        fn write16(&mut self, a: u32, v: u16) {
            self.write8(a, v as u8);
            self.write8(a + 1, (v >> 8) as u8);
        }
        fn write32(&mut self, a: u32, v: u32) {
            for i in 0..4 {
                self.write8(a + i, (v >> (8 * i)) as u8);
            }
        }
    }

    fn run(arms: &[u32]) -> (Arm7, FlatBus) {
        let mut bus = FlatBus::new(0x0800_0000, arms);
        let mut cpu = Arm7::new();
        cpu.r[15] = 0x0800_0000;
        for _ in 0..arms.len() {
            cpu.step(&mut bus);
        }
        (cpu, bus)
    }

    #[test]
    fn msr_writes_flags_in_both_forms() {
        // msr cpsr_f, #0x40000000 (rot 1, imm 1) sets Z.
        let (cpu, _) = run(&[0xe328_f101]);
        assert_ne!(cpu.cpsr & Z, 0);
        // msr cpsr_f, r1 with r1 = 0 clears Z; the register form must decode.
        let (cpu, _) = run(&[0xe328_f101, 0xe3a0_1000, 0xe128_f001]);
        assert_eq!(cpu.cpsr & Z, 0);
        // mov r1, #0x40000000 ; msr cpsr_f, r1 sets Z.
        let (cpu, _) = run(&[0xe3a0_1101, 0xe128_f001]);
        assert_ne!(cpu.cpsr & Z, 0);
    }

    #[test]
    fn prefetch_queue_hides_a_store_into_the_next_instruction() {
        // Self-modifying code: overwrite the instruction one slot ahead and
        // check the already-prefetched one runs instead of the new one.
        // mov r0,#0x08000000 ; mov r1,#1 ; mov r2,#2 ;
        // str r1,[r0,#8] ; mov r3,#0x55
        let mut bus = FlatBus::new(0x0800_0000, &[
            0xe3a0_0408, // mov r0, #0x08000000
            0xe3a0_1001, // mov r1, #1
            0xe3a0_2002, // mov r2, #2
            0xe580_1010, // str r1, [r0, #16] (overwrites slot 4)
            0xe3a0_3055, // mov r3, #0x55  (already prefetched)
        ]);
        let mut cpu = Arm7::new();
        cpu.r[15] = 0x0800_0000;
        for _ in 0..5 {
            cpu.step(&mut bus);
        }
        // The store landed in memory, but the CPU ran the prefetched copy of
        // slot 4, so r3 is 0x55 rather than the stored 1.
        assert_eq!(bus.read32(0x0800_0010), 1);
        assert_eq!(cpu.r[3], 0x55, "the prefetched mov r3,#0x55 ran, not the store");
    }

    #[test]
    fn msr_in_user_mode_only_writes_the_flags_byte() {
        // msr cpsr_c, #0x1f (System) then msr cpsr_c, #0x13: in User mode the
        // control byte is read-only, so the mode must not change.
        let (cpu, _) = run(&[0xe321_f01f, 0xe321_f013]);
        assert_eq!(cpu.mode(), 0x13, "System mode 0x1f -> 0x13 is allowed");
        let (cpu, _) = run(&[0xe321_f010, 0xe321_f013]);
        assert_eq!(cpu.mode(), 0x10, "in User mode the mode field is read-only");
        // In a privileged mode writing the control byte forces bit 4 of the
        // mode: 0x8a -> 0x9a.
        let (cpu, _) = run(&[0xe3a0_108a, 0xe121_f001]); // mov r1,#0x8a ; msr cpsr_c, r1
        assert_eq!(cpu.cpsr & 0x1f, 0x1a, "mode bit 4 is forced");
    }

    #[test]
    fn long_multiply_uses_hi_lo_order_and_n_flag() {
        // mov r0, #2 ; mov r1, #0x80000000 ; umulls r3, r2, r0, r1
        // 2 * 0x80000000 = 0x1_00000000 -> r2 = lo = 0, r3 = hi = 1
        let (cpu, _) = run(&[0xe3a0_0002, 0xe3a0_1102, 0xe093_2190]);
        assert_eq!(cpu.r[2], 0);
        assert_eq!(cpu.r[3], 1);
        // Negative: mov r0, #-1 ; mov r1, #2 ; smulls r3, r2, r0, r1
        // -1 * 2 = -2 = 0xffffffff_fffffffe -> r2 = lo, r3 = hi, N set.
        let (cpu, _) = run(&[0xe3e0_0000, 0xe3a0_1002, 0xe0d3_2190]);
        assert_eq!(cpu.r[2], 0xffff_fffe);
        assert_eq!(cpu.r[3], 0xffff_ffff);
        assert_ne!(cpu.cpsr & N, 0);
    }

    #[test]
    fn fiq_mode_does_not_clobber_pc() {
        // msr cpsr, #0x11 (FIQ) ; mov r0, #1 ; msr cpsr, #0x1f (SYS)
        let (cpu, _) = run(&[0xe321_f011, 0xe3a0_0001, 0xe321_f01f]);
        assert_eq!(cpu.mode(), 0x1f);
        assert_eq!(cpu.r[0], 1);
    }

    #[test]
    fn thumb_lsr_immediate_is_a_shift() {
        // Thumb: mov r0, #64 (0x2040) ; lsr r0, r0, #6 (0x0c80) -> r0 = 1
        let mut bus = FlatBus::new(0x0800_0000, &[0, 0]);
        bus.write16_at(0, 0x2064);
        bus.write16_at(1, 0x0980);
        let mut cpu = Arm7::new();
        cpu.r[15] = 0x0800_0000;
        cpu.cpsr |= T;
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.r[0], 1);
    }

    #[test]
    fn msr_to_spsr_applies_bit4_through_the_read_value() {
        // In SVC mode: msr spsr_c, r1 with r1 = 0x88 stores 0x88 (bit 4 is
        // not forced into the result; GetSPSR ORs bit 4 on read only).
        let (cpu, _) = run(&[0xe3a0_1088, 0xe161_f001]);
        assert_eq!(cpu.spsr[1], 0x88, "no forced bit 4 in the stored SPSR");
        // mrs r0, spsr then reads it back with bit 4 set: 0x88 | 0x10 = 0x98.
        let (cpu, _) = run(&[0xe3a0_1088, 0xe161_f001, 0xe14f_0000]);
        assert_eq!(cpu.r[0] & 0xff, 0x98);
    }

    #[test]
    fn msr_that_flips_t_keeps_the_architectural_pc() {
        // msr cpsr_c, #0xbb sets T and mode UND (0x1b). The architectural R15
        // after an ARM instruction stays base+8 even though the state flipped
        // to Thumb (where the fetch pointer is arch-4).
        let (cpu, _) = run(&[0xe321_f0bb]);
        assert_ne!(cpu.cpsr & T, 0);
        assert_eq!(cpu.mode(), MODE_UND);
        let arch = cpu.r[15].wrapping_add(4); // Thumb snapshot bias after the flip
        assert_eq!(arch, 0x0800_0000 + 12, "arch R15 is base+12, as the vectors show");
    }

    #[test]
    fn stm_user_bank_writeback_lands_in_the_user_bank() {
        // In FIQ mode: stmib r13!, {r3}^ — the writeback goes to the user's
        // r13, not FIQ's.
        let mut bus = FlatBus::new(0x0200_0000, &[0]);
        bus.write32(0x0200_0000, 0xe9e_d0008); // stmib r13!, {r3}^
        let mut cpu = Arm7::new();
        cpu.cpsr = MODE_FIQ | I | F;
        cpu.r[13] = 0x0200_0100; // FIQ sp (live)
        cpu.r_fiq[5] = 0x0200_0400; // user sp, stashed in the FIQ bank
        cpu.r[3] = 0xdead_beef;
        cpu.r[15] = 0x0200_0000;
        cpu.step(&mut bus);
        // Address and new base come from the FIQ sp (read before the switch),
        // and the writeback lands in the user's r13.
        assert_eq!(cpu.r_fiq[5], 0x0200_0104, "writeback landed in the user bank");
        assert_eq!(cpu.r[13], 0x0200_0100, "FIQ sp untouched");
    }

    #[test]
    fn thumb_mul_sets_c_from_the_booth_model() {
        // Thumb muls r3, r1, r3 with values where the carry must be clear.
        // From the SST fixture: r1 = 0x08ee873e, r3 = 0x3b9fc470 -> C = 0.
        let mut bus = FlatBus::new(0x0800_0000, &[0, 0]);
        bus.write16_at(0, 0x434b); // muls r3, r1
        let mut cpu = Arm7::new();
        cpu.cpsr = T | 0x7000_0000; // C=1 initially so we see it get cleared
        cpu.r[1] = 0x08ee_873e;
        cpu.r[3] = 0x3b9f_c470;
        cpu.r[15] = 0x0800_0000;
        cpu.step(&mut bus);
        assert_eq!(cpu.r[3], 0x08ee_873e_u32.wrapping_mul(0x3b9f_c470));
        assert_eq!(cpu.cpsr & C, 0, "C cleared by the Booth carry model");
    }
}

//! SingleStepTests ARM7TDMI vector runner (ARM + Thumb, ARMv4T).
//!
//! The fixture (`tests/data/arm7_sample.bin`, built by `tools/arm7_to_bin.py`)
//! holds a sample of the SingleStepTests ARM7TDMI vectors across all 45
//! instruction-category files: ARM and Thumb, data processing, loads/stores,
//! LDM/STM, branches, multiplies, PSR moves, SWI/undefined.
//!
//! Each vector gives the full register/banked/CPSR state before and after one
//! instruction, the memory transactions, the opcode and where it lives. The
//! test bus answers instruction fetches with the opcode (at `base_addr`) or
//! the address itself, and data reads from the transaction list.
//!
//! Set `EZGB_ARM7_BIN=<file>` to run a larger fixture built the same way.

use ezgb::arm7::{Arm7, ArmBus, MODE_ABT, MODE_FIQ, MODE_IRQ, MODE_SVC, MODE_UND};
use std::collections::HashMap;

struct Bus {
    mem: HashMap<u32, u32>,
    writes: Vec<(u8, u32, u32)>,
    opcode: u32,
    base_addr: u32,
    fetch_hits: u32,
}


impl Bus {
    fn new() -> Self {
        Self { mem: HashMap::new(), writes: Vec::new(), opcode: 0, base_addr: 0, fetch_hits: 0 }
    }
}

impl ArmBus for Bus {
    fn fetch32(&mut self, addr: u32) -> u32 {
        self.fetch_hits += 1;
        if addr == self.base_addr {
            return self.opcode;
        }
        *self.mem.get(&addr).unwrap_or(&addr)
    }
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.fetch_hits += 1;
        if addr == self.base_addr {
            return self.opcode as u16;
        }
        *self.mem.get(&addr).unwrap_or(&addr) as u16
    }
    fn read8(&mut self, addr: u32) -> u8 {
        *self.mem.get(&addr).unwrap_or(&addr) as u8
    }
    fn read16(&mut self, addr: u32) -> u16 {
        *self.mem.get(&addr).unwrap_or(&addr) as u16
    }
    fn read32(&mut self, addr: u32) -> u32 {
        *self.mem.get(&addr).unwrap_or(&addr)
    }
    fn write8(&mut self, addr: u32, value: u8) {
        self.writes.push((1, addr, value as u32));
        self.mem.insert(addr, value as u32);
    }
    fn write16(&mut self, addr: u32, value: u16) {
        self.writes.push((2, addr, value as u32));
        self.mem.insert(addr & !1, value as u32);
    }
    fn write32(&mut self, addr: u32, value: u32) {
        self.writes.push((4, addr, value));
        self.mem.insert(addr & !3, value);
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct State {
    cpsr: u32,
    r: [u32; 16],
    banked: [u32; 15],
    spsr: [u32; 5],
    /// Read and discarded: the vector's pipeline/access bytes only matter
    /// for the bespoke cycle-accurate suites.
    #[allow(dead_code)]
    pipeline: [u32; 2],
    #[allow(dead_code)]
    access: u8,
}

struct Case {
    init: State,
    fin: State,
    txs: Vec<(u8, u8, u32, u32)>,
    opcode: u32,
    base_addr: u32,
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> u8 {
        let v = self.data[self.at];
        self.at += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        let v = u16::from_le_bytes([self.data[self.at], self.data[self.at + 1]]);
        self.at += 2;
        v
    }
    fn u32(&mut self) -> u32 {
        let v = u32::from_le_bytes(self.data[self.at..self.at + 4].try_into().unwrap());
        self.at += 4;
        v
    }
    fn state(&mut self, with_pipe: bool) -> State {
        let cpsr = self.u32();
        let mut r = [0u32; 16];
        for slot in r.iter_mut() {
            *slot = self.u32();
        }
        let mut banked = [0u32; 15];
        for slot in banked.iter_mut() {
            *slot = self.u32();
        }
        let mut spsr = [0u32; 5];
        for slot in spsr.iter_mut() {
            *slot = self.u32();
        }
        let mut pipeline = [0u32; 2];
        let mut access = 0u8;
        if with_pipe {
            pipeline[0] = self.u32();
            pipeline[1] = self.u32();
            access = self.u32() as u8;
        }
        State { cpsr, r, banked, spsr, pipeline, access }
    }
}

fn load(path: &str) -> Vec<Case> {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    assert_eq!(&data[..8], b"EZGARM01", "{path}: bad magic");
    let mut r = Reader { data: &data, at: 8 };
    let n = r.u32() as usize;
    let mut cases = Vec::with_capacity(n);
    for _ in 0..n {
        let op = r.u32();
        let base = r.u32();
        let init = r.state(true);
        let fin = r.state(false);
        let ntx = r.u16() as usize;
        let mut txs = Vec::with_capacity(ntx);
        for _ in 0..ntx {
            let kind = r.u8();
            let size = r.u8();
            let addr = r.u32();
            let data = r.u32();
            txs.push((kind, size, addr, data));
        }
        cases.push(Case { init, fin, txs, opcode: op, base_addr: base });
    }
    assert_eq!(r.at, data.len(), "fixture has trailing bytes");
    cases
}

fn compare(name: &str, got: u32, want: u32, errs: &mut Vec<String>) {
    if got != want {
        errs.push(format!("{name}: got {got:08x} want {want:08x}"));
    }
}

fn run_case(c: &Case) -> Result<(), Vec<String>> {
    let mut bus = Bus::new();
    bus.opcode = c.opcode;
    bus.base_addr = c.base_addr;
    // Data reads come from the transaction list.
    for &(kind, _size, addr, data) in &c.txs {
        if kind == 1 {
            bus.mem.insert(addr, data);
            // Unaligned half/word reads in the vectors can also be asked at
            // a masked address; seed that too.
            bus.mem.entry(addr & !3).or_insert(data);
        }
    }
    let mut cpu = Arm7::new();
    cpu.cpsr = c.init.cpsr;
    let mode = c.init.cpsr & 0x1f;
    for i in 0..16 {
        cpu.r[i] = c.init.r[i];
    }
    // The vector's r[15] is the architectural PC (instruction + bias); the
    // core's r[15] is the fetch pointer, i.e. the instruction address.
    cpu.r[15] = c.base_addr;
    // Vectors hold the User view in r[0..16] and every mode's own bank in
    // banked[] = fiq r8-r14, then svc, abt, irq, und pairs.
    cpu.r_user = [c.init.r[13], c.init.r[14]];
    let pairs = [
        (MODE_SVC, &mut cpu.r_svc, 7),
        (MODE_ABT, &mut cpu.r_abt, 9),
        (MODE_IRQ, &mut cpu.r_irq, 11),
        (MODE_UND, &mut cpu.r_und, 13),
    ];
    for (m, bank, off) in pairs {
        bank.copy_from_slice(&c.init.banked[off..off + 2]);
        if mode == m {
            cpu.r[13] = bank[0];
            cpu.r[14] = bank[1];
        }
    }
    if mode == MODE_FIQ {
        // r8-r14 are the FIQ bank; the user's r8-r14 wait in r_fiq.
        cpu.r[8..15].copy_from_slice(&c.init.banked[0..7]);
        cpu.r_fiq.copy_from_slice(&c.init.r[8..15]);
    } else {
        cpu.r_fiq.copy_from_slice(&c.init.banked[0..7]);
    }
    cpu.spsr = c.init.spsr;
    cpu.step(&mut bus);
    if std::env::var_os("EZGB_ARM7_DBG").is_some() {
        eprintln!("dbg: r13={:08x} r14={:08x} r15={:08x} cpsr={:08x} mode={:02x}",
            cpu.r[13], cpu.r[14], cpu.r[15], cpu.cpsr, cpu.mode());
    }
    let (got_r, got_banked) = cpu.vector_snapshot();
    let mut errs = Vec::new();
    compare("cpsr", cpu.cpsr, c.fin.cpsr, &mut errs);
    for (i, (&g, &w)) in got_r.iter().zip(c.fin.r.iter()).enumerate() {
        compare(&format!("r{i}"), g, w, &mut errs);
    }
    for (i, (&g, &w)) in got_banked.iter().zip(c.fin.banked.iter()).enumerate() {
        compare(&format!("bank{i}"), g, w, &mut errs);
    }
    for i in 0..5 {
        compare(&format!("spsr{i}"), cpu.spsr[i], c.fin.spsr[i], &mut errs);
    }
    // Compare the writes with the vector's write transactions.
    let want: Vec<(u8, u32, u32)> = c
        .txs
        .iter()
        .filter(|t| t.0 == 2)
        .map(|t| (t.1, t.2, t.3))
        .collect();
    if bus.writes.len() != want.len() {
        errs.push(format!("writes: got {:?} want {:?}", bus.writes, want));
    } else {
        for (g, w) in bus.writes.iter().zip(want.iter()) {
            if g.0 != w.0 || g.1 & !3 != w.1 & !3 || (g.0 == 4 && g.2 != w.2) || (g.0 == 1 && g.2 as u8 != w.2 as u8) {
                errs.push(format!("write: got {:?} want {:?}", g, w));
            }
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// Run every case of one fixture and report; returns failed count.
fn run_fixture(path: &str, label: &str) -> (usize, usize, usize) {
    let cases = load(path);
    let mut bad = 0;
    let mut hist: std::collections::HashMap<(u32, u32, u32), u32> = std::collections::HashMap::new();
    for (i, c) in cases.iter().enumerate() {
        if let Err(errs) = run_case(c) {
            bad += 1;
            if std::env::var_os("EZGB_ARM7_HIST").is_some() {
                // bucket by bits 27-25 and 24-21
                let t = c.init.cpsr >> 5 & 1;
                let cls = if t != 0 { c.opcode >> 10 & 0x3f } else { c.opcode >> 21 & 0xf };
                *hist.entry((0, t, cls)).or_insert(0) += 1;
            }
            if std::env::var_os("EZGB_ARM7_ALL").is_some() {
                eprintln!("FAIL {i} op={:08x} cpsr={:08x} {}", c.opcode, c.init.cpsr, errs.join("; "));
            }
            if bad <= 5 || i == 0 {
                eprintln!(
                    "case {i} op={:08x} base={:08x} cpsr={:08x} txs={:?}: {}",
                    c.opcode,
                    c.base_addr,
                    c.init.cpsr,
                    c.txs,
                    errs.join("; ")
                );
            }
        }
    }
    if std::env::var_os("EZGB_ARM7_HIST").is_some() {
        let mut v: Vec<_> = hist.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        for ((_, grp, op), n) in v.iter().take(20) {
            eprintln!("hist grp={grp} op={op:2} x{n}");
        }
    }
    let mut tot = [0u32; 2];
    for c in &cases { tot[(c.init.cpsr >> 5 & 1) as usize] += 1; }
    let passed = cases.len() - bad;
    eprintln!(
        "arm7-sst {label}: {} cases, {} failed, {} passed (ARM total {}, Thumb total {})",
        cases.len(), bad, passed, tot[0], tot[1]
    );
    (cases.len(), bad, passed)
}

#[test]
fn arm7_sample_vectors() {
    let path = "tests/data/arm7_sample.bin";
    let (count, _bad, passed) = run_fixture(path, "sample");
    assert!(count >= 500, "expected a sample of at least 500 cases");
    // Raise this floor when a fix lands, never lower it.
    assert!(passed >= ARM7_FLOOR, "arm7 vectors regressed: {passed} passed, floor {ARM7_FLOOR}");
}

/// Runs the full 9000-case fixture when `EZGB_ARM7_BIN` points at it.
/// Build it with `tools/arm7_to_bin.py <sst-dir> /tmp/arm7_full.bin 200`.
#[test]
fn arm7_full_vectors() {
    let Some(path) = std::env::var_os("EZGB_ARM7_BIN").map(|p| p.to_string_lossy().into_owned()) else {
        eprintln!("arm7-sst: EZGB_ARM7_BIN not set; skipping full fixture");
        return;
    };
    let (_count, _bad, passed) = run_fixture(&path, "full");
    assert!(passed >= ARM7_FULL_FLOOR, "arm7 full vectors regressed: {passed} passed, floor {ARM7_FULL_FLOOR}");
}

/// Lowest passing count this fixture is known to reach. Bump it when a fix
/// lands, never lower it.
const ARM7_FLOOR: usize = 900;

/// Same for the 9000-case fixture (`EZGB_ARM7_BIN`). 9000/9000 observed.
const ARM7_FULL_FLOOR: usize = 9000;


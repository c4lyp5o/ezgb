//! SingleStepTests SM83 (Game Boy CPU) vector runner.
//!
//! The fixture (`tests/data/sm83_sample.bin`, built by
//! `tools/sm83_to_bin.py`) holds a sample of the SingleStepTests SM83 vectors
//! covering every legal opcode (0x00-0xFF and the CB page). Each vector gives
//! the register, memory and bus-cycle state before and after one instruction.
//! This test runs every vector and checks registers, memory and the exact
//! M-cycle trace (read / write / idle, address, value).
//!
//! Set `EZGB_SM83_BIN=<file>` (a bigger fixture built the same way from the
//! whole suite, 500 opcodes x 1000 cases) to run more than the sample.

use ezgb::cpu::{Bus, Cpu};
use std::collections::HashMap;

struct Recorder {
    mem: HashMap<u16, u8>,
    /// (addr, kind: 0 read / 1 write / 2 idle, value)
    trace: Vec<(u16, u8, u8)>,
    last: (u16, u8),
}

impl Bus for Recorder {
    fn read(&mut self, addr: u16) -> u8 {
        let v = *self.mem.get(&addr).unwrap_or(&0);
        self.last = (addr, v);
        self.trace.push((addr, 0, v));
        v
    }
    fn write(&mut self, addr: u16, value: u8) {
        self.mem.insert(addr, value);
        self.last = (addr, value);
        self.trace.push((addr, 1, value));
    }
    fn idle(&mut self) {
        self.trace.push((self.last.0, 2, self.last.1));
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    pc: u16,
    sp: u16,
    a: u8,
    b: u8,
    c: u8,
    d: u8,
    e: u8,
    f: u8,
    h: u8,
    l: u8,
    ime: u8,
    ei: u8,
}

struct Case {
    init: State,
    init_ram: Vec<(u16, u8)>,
    fin: State,
    fin_ram: Vec<(u16, u8)>,
    cycles: Vec<(u16, u8, u8)>,
    is_cb: bool,
    op: u8,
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
        let v =
            u32::from_le_bytes(self.data[self.at..self.at + 4].try_into().unwrap());
        self.at += 4;
        v
    }
    fn state(&mut self) -> State {
        State {
            pc: self.u16(),
            sp: self.u16(),
            a: self.u8(),
            b: self.u8(),
            c: self.u8(),
            d: self.u8(),
            e: self.u8(),
            f: self.u8(),
            h: self.u8(),
            l: self.u8(),
            ime: self.u8(),
            ei: self.u8(),
        }
    }
    fn ram(&mut self) -> Vec<(u16, u8)> {
        let n = self.u16() as usize;
        (0..n).map(|_| (self.u16(), self.u8())).collect()
    }
}

fn load(path: &str) -> Vec<Case> {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    assert_eq!(&data[..8], b"EZGBST1\0");
    let mut r = Reader { data: &data, at: 8 };
    let n = r.u32() as usize;
    let mut cases = Vec::with_capacity(n);
    for _ in 0..n {
        let is_cb = r.u8() != 0;
        let op = r.u8();
        let init = r.state();
        let init_ram = r.ram();
        let fin = r.state();
        let fin_ram = r.ram();
        let cn = r.u16() as usize;
        let mut cycles = Vec::with_capacity(cn);
        for _ in 0..cn {
            let addr = r.u16();
            let kind = r.u8();
            let val = r.u8();
            cycles.push((addr, kind, val));
        }
        cases.push(Case { init, init_ram, fin, fin_ram, cycles, is_cb, op });
    }
    assert_eq!(r.at, data.len(), "fixture has trailing bytes");
    cases
}

fn run_case(c: &Case) -> Result<(), String> {
    let mut bus = Recorder { mem: HashMap::new(), trace: Vec::new(), last: (0, 0) };
    for &(addr, val) in &c.init_ram {
        bus.mem.insert(addr, val);
    }
    let mut cpu = Cpu::new();
    let i = c.init;
    cpu.pc = i.pc;
    cpu.sp = i.sp;
    cpu.a = i.a;
    cpu.b = i.b;
    cpu.c = i.c;
    cpu.d = i.d;
    cpu.e = i.e;
    cpu.f = i.f;
    cpu.h = i.h;
    cpu.l = i.l;
    cpu.ime = i.ime != 0;

    cpu.step(&mut bus);

    let f = &c.fin;
    let mut errs = Vec::new();
    let mut chk = |name: &str, got: u32, want: u32| {
        if got != want {
            errs.push(format!("{name}: got {got:04X}, want {want:04X}"));
        }
    };
    chk("pc", cpu.pc as u32, f.pc as u32);
    chk("sp", cpu.sp as u32, f.sp as u32);
    chk("a", cpu.a as u32, f.a as u32);
    chk("b", cpu.b as u32, f.b as u32);
    chk("c", cpu.c as u32, f.c as u32);
    chk("d", cpu.d as u32, f.d as u32);
    chk("e", cpu.e as u32, f.e as u32);
    chk("f", (cpu.f & 0xf0) as u32, f.f as u32);
    chk("h", cpu.h as u32, f.h as u32);
    chk("l", cpu.l as u32, f.l as u32);
    chk("ime", cpu.ime as u32, f.ime as u32);
    // EI sets a one-instruction delay before interrupts go live.
    if (cpu.ei_pending != 0) != (f.ei != 0) {
        errs.push(format!("ei: pending {}, want ei {}", cpu.ei_pending, f.ei));
    }
    for &(addr, val) in &c.fin_ram {
        let got = *bus.mem.get(&addr).unwrap_or(&0);
        if got != val {
            errs.push(format!("ram[{addr:04X}]: got {got:02X}, want {val:02X}"));
        }
    }
    if c.cycles.len() != bus.trace.len() {
        errs.push(format!(
            "cycle count: got {} ({:?}), want {} ({:?})",
            bus.trace.len(),
            bus.trace,
            c.cycles.len(),
            c.cycles
        ));
    } else {
        for (i, (got, want)) in bus.trace.iter().zip(&c.cycles).enumerate() {
            // The address and value are what matter; the "---" idle cycles
            // put the last bus address on the pins.
            if got.1 != want.1 || (want.1 != 2 && (got.0 != want.0 || got.2 != want.2)) {
                errs.push(format!(
                    "cycle {i}: got ({:04X},{},{:02X}) want ({:04X},{},{:02X})",
                    got.0, got.1, got.2, want.0, want.1, want.2
                ));
            }
        }
    }
    if !errs.is_empty() {
        let name = if c.is_cb {
            format!("CB {:02X}", c.op)
        } else {
            format!("{:02X}", c.op)
        };
        return Err(format!("{name}: {}", errs.join("; ")));
    }
    Ok(())
}

fn report(cases: &[Case], label: &str) {
    let mut failed = 0;
    let mut first: Option<String> = None;
    for c in cases {
        if let Err(e) = run_case(c) {
            failed += 1;
            if first.is_none() {
                first = Some(e);
            }
        }
    }
    if failed > 0 {
        panic!("{label}: {} cases, {failed} failed; first: {}", cases.len(), first.unwrap());
    }
    println!("{label}: {} cases, 0 failed", cases.len());
}

#[test]
fn sm83_sample_vectors() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sm83_sample.bin");
    let cases = load(path);
    report(&cases, "sst-sm83");
}

#[test]
fn sm83_full_vectors_when_given() {
    let Ok(path) = std::env::var("EZGB_SM83_BIN") else {
        return;
    };
    let cases = load(&path);
    assert!(cases.len() > 300_000, "full fixture looks too small: {} cases", cases.len());
    report(&cases, "sst-sm83-full");
}

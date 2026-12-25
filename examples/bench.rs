//! Frame-time benchmark on synthetic programs; no game ROM needed.
//!
//! `cargo run --release --example bench [FRAMES]` prints the best of five
//! runs for each workload.

use std::path::Path;
use std::time::Instant;

use ezgb::arm7::ArmBus;
use ezgb::console::Console;
use ezgb::gba::Gba;
use ezgb::machine::Machine;

/// xorshift64*: the same scene every time.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u8 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8
    }
}

/// What a program does with the rest of the frame.
#[derive(Clone, Copy, PartialEq)]
enum Wait {
    /// Nothing: it works on.
    Busy,
    /// Sleeps until VBlank.
    Halt,
    /// Reads the line counter until VBlank.
    Poll,
}

/// Game Boy: `rounds` passes over work RAM with a subroutine call, then `wait`.
fn gb(cgb: bool, rounds: u16, wait: Wait) -> Box<Machine> {
    let [lo, hi] = rounds.to_le_bytes();
    let mut code = vec![
        0x31, 0xfe, 0xdf, // LD SP,$DFFE
        0x21, 0x00, 0xc0, 0x11, 0x00, 0x40, 0x01, lo, hi, // main: LD HL/DE/BC
        0x1a, 0xae, 0x81, 0x22, 0x13, // loop: LD A,(DE); XOR (HL); ADD C; LD (HL+),A; INC DE
        0xcd, 0x00, 0x02, 0x0b, 0x78, 0xb1, 0x20, 0xf3, // CALL $0200; DEC BC; LD A,B; OR C; JR NZ
    ];
    code.extend_from_slice(match wait {
        Wait::Busy => &[],
        Wait::Halt => &[0x76, 0x00, 0xaf, 0xe0, 0x0f], // HALT; NOP; clear IF
        Wait::Poll => &[0xf0, 0x44, 0xfe, 0x90, 0x20, 0xfa, 0xf0, 0x44, 0xfe, 0x90, 0x28, 0xfa],
    });
    code.extend([0xc3, 0x53, 0x01]); // JP main
    let mut rom = vec![0u8; 0x8000];
    let mut random = Random(77);
    rom[0x4000..].fill_with(|| random.next());
    rom[0x100..0x104].copy_from_slice(&[0x00, 0xc3, 0x50, 0x01]);
    rom[0x143] = if cgb { 0x80 } else { 0 };
    rom[0x150..0x150 + code.len()].copy_from_slice(&code);
    rom[0x200..0x207].copy_from_slice(&[0xf5, 0xe6, 0x0f, 0xcb, 0x37, 0xf1, 0xc9]); // PUSH AF..POP AF; RET
    let Ok(Console::Gb(mut m)) = Console::from_image(Path::new("bench.gb"), &rom) else {
        panic!("the ROM is valid")
    };
    m.ie = 1;
    m
}

/// Random tiles, 40 sprites and a window over the lower half, all four sound
/// channels on.
fn gb_scene(m: &mut Machine) {
    let mut random = Random(9);
    let p = &mut m.ppu;
    p.vram.fill_with(|| random.next());
    p.oam.fill_with(|| random.next() % 160);
    for i in 0..64 {
        for side in 0..2 {
            p.set_cram_index(side, i);
            p.cram_write(side, random.next());
        }
    }
    (p.scx, p.scy, p.wx, p.wy, p.lcdc) = (3, 5, 60, 72, 0xf3);
    let sound = [
        (0xff26, 0x80), (0xff25, 0xff), (0xff24, 0x77), (0xff12, 0xf0), (0xff13, 0x00), (0xff14, 0x87),
        (0xff17, 0xf0), (0xff18, 0x80), (0xff19, 0x86), (0xff1a, 0x80), (0xff1c, 0x20), (0xff1d, 0x00),
        (0xff1e, 0x86), (0xff21, 0xf0), (0xff22, 0x33), (0xff23, 0x80),
    ];
    for (reg, value) in sound {
        m.apu.write(reg, value);
    }
}

/// Game Boy Advance: `rounds` passes over both work RAMs, then `wait`.
fn gba(thumb: bool, rounds: u32, wait: Wait) -> Box<Gba> {
    let mut code: Vec<u32> = vec![0xe3a0_0402, 0xe3a0_1403]; // MOV R0,#$02000000; MOV R1,#$03000000
    if thumb {
        code.extend([0xe28f_8001, 0xe12f_ff18]); // ADD R8,PC,#1; BX R8
        let half: [u16; 12] = [
            0x2201, 0x0312, // main: MOV R2,#1; LSL R2,#12
            0x5883, 0x189b, 0x405c, 0x508c, // loop: LDR R3,[R0,R2]; ADD R3,R2; EOR R4,R3; STR R4,[R1,R2]
            0x00e5, 0x3a04, 0xd1f8, // LSL R5,R4,#3; SUB R2,#4; BNE loop
            0xe7f5, 0, 0, // B main
        ];
        code.extend(half.as_chunks::<2>().0.iter().map(|h| u32::from(h[0]) | u32::from(h[1]) << 16));
    } else {
        code.extend([
            0xe3a0_2000 | rounds, // main: MOV R2,#rounds (an ARM immediate)
            0xe790_3002, 0xe083_3182, 0xe024_4003, // loop: LDR R3,[R0,R2]; ADD R3,R2,LSL #3; EOR R4,R3
            0xe781_4002, 0xe005_0493, 0xe252_2004, 0x1aff_fff8, // STR R4,[R1,R2]; MUL; SUBS R2,#4; BNE
        ]);
        code.extend_from_slice(match wait {
            Wait::Busy => &[],
            // SWI Halt; then clear the VBlank flag in IF.
            Wait::Halt => &[0xef02_0000, 0xe3a0_6404, 0xe286_6c02, 0xe3a0_7001, 0xe1c6_70b2],
            // Until VCOUNT is 160, then until it is not.
            Wait::Poll => &[
                0xe3a0_6404, 0xe1d6_70b6, 0xe357_00a0, 0x1aff_fffc, 0xe1d6_70b6, 0xe357_00a0, 0x0aff_fffc,
            ],
        });
        let back = 2u32.wrapping_sub(code.len() as u32 + 2);
        code.push(0xea00_0000 | back & 0xff_ffff); // B main
    }
    let mut rom: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    rom.resize(0x1000, 0);
    let Ok(Console::Gba(mut m)) = Console::from_image(Path::new("bench.gba"), &rom) else {
        panic!("the ROM is valid")
    };
    m.bus.write16(0x0400_0004, 8); // VBlank interrupt, seen by Halt only
    m.bus.write16(0x0400_0200, 1);
    m.bus.write16(0x0400_0204, 0x4317); // the wait states games set
    m
}

/// Random tiles and 128 sprites in `mode`, and sound from a queue that DMA
/// keeps full.
fn gba_scene(m: &mut Gba, mode: u16, blend: bool) {
    let mut random = Random(9);
    let b = &mut m.bus;
    b.ewram.fill_with(|| random.next());
    b.vram.fill_with(|| if random.next().is_multiple_of(3) { 0 } else { random.next() });
    b.palette.fill_with(|| random.next());
    for sprite in b.oam.as_chunks_mut::<8>().0 {
        // 32 x 32, all over the screen, four palettes and priorities.
        let (y, x, tile) = (random.next() % 160, random.next(), random.next());
        sprite[..6].copy_from_slice(&[y, 0, x, 0x80, tile, random.next() & 0x0c]);
        if mode == 2 {
            sprite[1] = 1; // turned
        }
        sprite[7] = u8::from(random.next() > 200);
    }
    for bg in 0..4u32 {
        let affine = if mode == 2 { 0x4000 } else { 0 };
        b.write16(0x0400_0008 + bg * 2, affine | (16 + bg as u16 * 4) << 8 | bg as u16);
        b.write16(0x0400_0010 + bg * 4, 3 + bg as u16);
    }
    for (reg, value) in [(0x20, 0x0140), (0x22, 0x40), (0x24, 0xffc0), (0x26, 0x0140)] {
        b.write16(0x0400_0000 + reg, value);
        b.write16(0x0400_0010 + reg, value);
    }
    if blend {
        // Half and half inside a window.
        for (reg, value) in [(0x40, 0x14c8), (0x44, 0x0a96), (0x48, 0x3f), (0x4a, 0x1f), (0x50, 0x3e41), (0x52, 0x0808)] {
            b.write16(0x0400_0000 + reg, value);
        }
    }
    b.write16(0x0400_0000, mode | 0x1f40 | if blend { 0x2000 } else { 0 });
    b.write16(0x0400_0084, 0x80);
    b.write16(0x0400_0082, 0x0304);
    b.write32(0x0400_00bc, 0x0200_0000);
    b.write32(0x0400_00c0, 0x0400_00a0);
    b.write16(0x0400_00c6, 0xb640);
    b.write16(0x0400_0100, 0xfc00); // 16 kHz
    b.write16(0x0400_0102, 0x80);
}

fn main() {
    let frames: u64 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(200);
    let mut workloads: Vec<(&str, Console)> = Vec::new();
    for (name, cgb, rounds, wait) in [
        ("gb busy", false, 0x400, Wait::Busy),
        ("gb halt", false, 0x100, Wait::Halt),
        ("gb poll", false, 0x100, Wait::Poll),
        ("gbc busy", true, 0x400, Wait::Busy),
        ("gbc halt", true, 0x100, Wait::Halt),
    ] {
        let mut m = gb(cgb, rounds, wait);
        gb_scene(&mut m);
        workloads.push((name, Console::Gb(m)));
    }
    // ARM immediates: 0xa01 is $1000, 0xb01 is $400.
    for (name, thumb, rounds, wait, mode, blend) in [
        ("gba arm", false, 0xa01, Wait::Busy, 0, false),
        ("gba thumb", true, 0, Wait::Busy, 0, false),
        ("gba halt", false, 0xb01, Wait::Halt, 0, false),
        ("gba poll", false, 0xb01, Wait::Poll, 0, false),
        ("gba blend", false, 0xb01, Wait::Halt, 0, true),
        ("gba turn", false, 0xb01, Wait::Halt, 2, false),
        ("gba bitmap", false, 0xb01, Wait::Halt, 3, false),
    ] {
        let mut m = gba(thumb, rounds, wait);
        gba_scene(&mut m, mode, blend);
        workloads.push((name, Console::Gba(m)));
    }
    let mut samples = Vec::new();
    for (name, mut m) in workloads {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..frames {
                m.run_frame();
                samples.clear();
                m.drain_into(&mut samples);
            }
            best = best.min(start.elapsed().as_secs_f64() / frames as f64);
        }
        assert_eq!(m.frames_run(), frames * 5, "{name}");
        assert!(samples.iter().any(|&s| s != 0), "{name}: no sound");
        let pc = match &m {
            Console::Gb(m) => u32::from(m.cpu.pc),
            Console::Gba(m) => m.cpu.r[15] & !0x800_0000,
        };
        assert!(pc < 0x210, "{name}: the program ran away to {pc:x}");
        println!("{name:10} {:7.3} ms/frame {:6.0} fps", best * 1e3, 1.0 / best);
    }
}

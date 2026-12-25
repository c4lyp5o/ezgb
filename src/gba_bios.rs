//! The Game Boy Advance BIOS without its ROM: the calls games make, and what
//! it does around an interrupt handler. Unused when a real image is loaded.

use crate::arm7::ArmBus;
use crate::gba::{Gba, GbaBus, IRQ_FLAGS, SWI_IRQ_RETURN, io, irq};

/// One call. Arguments and results are in the first registers.
pub(crate) fn call(m: &mut Gba, number: u32) {
    // Getting into the BIOS and back takes about this long.
    m.bus.idle(40);
    let [r0, r1, r2, r3] = [m.cpu.r[0], m.cpu.r[1], m.cpu.r[2], m.cpu.r[3]];
    match number {
        0x00 => return soft_reset(m),
        0x01 => register_ram_reset(&mut m.bus, r0),
        0x02 => m.bus.halt(false),
        0x03 => m.bus.halt(true),
        0x04 => wait(m, r0 != 0, r1 as u16),
        0x05 => wait(m, true, irq::VBLANK),
        0x06 => divide(m, r0 as i32, r1 as i32),
        0x07 => divide(m, r1 as i32, r0 as i32),
        0x08 => m.cpu.r[0] = r0.isqrt(),
        0x09 => m.cpu.r[0] = arctan(r0 as i32) as u32,
        0x0a => m.cpu.r[0] = arctan2(r0 as i16, r1 as i16),
        0x0b => copy(&mut m.bus, r0, r1, r2 & 0x1f_ffff, r2 & 1 << 26 != 0, r2 & 1 << 24 != 0),
        // The fast one moves eight words at a time.
        0x0c => copy(&mut m.bus, r0, r1, (r2 & 0x1f_ffff).next_multiple_of(8), true, r2 & 1 << 24 != 0),
        0x0d => m.cpu.r[0] = 0xbaae_187f, // the checksum of the real one
        0x0e => bg_affine(&mut m.bus, r0, r1, r2),
        0x0f => object_affine(&mut m.bus, r0, r1, r2, r3),
        0x10 => unpack_bits(&mut m.bus, r0, r1, r2),
        0x11 | 0x12 => unpack(&mut m.bus, r0, r1, number == 0x12, lz77),
        0x13 => huffman(&mut m.bus, r0, r1),
        0x14 | 0x15 => unpack(&mut m.bus, r0, r1, number == 0x15, run_length),
        0x16 | 0x17 => unpack(&mut m.bus, r0, r1, number == 0x17, |bus, src, size| {
            let mut sum = 0u8;
            (0..size).map(|i| {
                sum = sum.wrapping_add(bus.read8(src + i));
                sum
            }).collect()
        }),
        0x18 => unpack(&mut m.bus, r0, r1, true, |bus, src, size| {
            let mut sum = 0u16;
            (0..size / 2).flat_map(|i| {
                sum = sum.wrapping_add(bus.read16(src + i * 2));
                sum.to_le_bytes()
            }).collect()
        }),
        0x1f => {
            // A note's pitch: `r1` is the key, `r2` 1/256 of a key.
            let base = f64::from(m.bus.read32(r0.wrapping_add(4)));
            let below = 180.0 - f64::from(r1) - f64::from(r2) / 256.0;
            m.cpu.r[0] = (base / (below / 12.0).exp2()) as u32;
        }
        SWI_IRQ_RETURN => return leave_interrupt(m),
        _ => {}
    }
    m.bus.bios_latch = 0xe3a0_2004;
}

// ---- interrupts and waiting ----------------------------------------------

/// The CPU has just taken an interrupt: save registers as the BIOS does and go
/// to the game's handler, which returns to a call only we know.
pub(crate) fn enter_interrupt(m: &mut Gba) {
    let handler = m.bus.read32(0x03ff_fffc);
    let cpu = &mut m.cpu;
    let sp = cpu.r[13].wrapping_sub(24);
    cpu.r[13] = sp;
    for (i, reg) in [0, 1, 2, 3, 12, 14].into_iter().enumerate() {
        m.bus.write32(sp.wrapping_add(4 * i as u32), cpu.r[reg]);
    }
    cpu.r[0] = 0x0400_0000;
    cpu.r[14] = crate::gba::IRQ_RETURN;
    cpu.r[15] = handler & !3;
    m.bus.bios_latch = 0xe25e_f004;
    m.bus.idle(20);
}

fn leave_interrupt(m: &mut Gba) {
    let sp = m.cpu.r[13];
    for (i, reg) in [0, 1, 2, 3, 12, 14].into_iter().enumerate() {
        m.cpu.r[reg] = m.bus.read32(sp.wrapping_add(4 * i as u32));
    }
    m.cpu.r[13] = sp.wrapping_add(24);
    // subs pc, lr, #4
    let back = m.cpu.r[14].wrapping_sub(4);
    let flags = m.cpu.get_spsr();
    m.cpu.write_cpsr(flags);
    m.cpu.branch(back);
    m.bus.bios_latch = 0xe55e_c002;
    if m.bus.wait != 0 && m.cpu.r[15] == m.bus.wait_pc && !waited(&mut m.bus) {
        m.bus.halt(false);
    }
}

/// Halt until the game's handler reports one of the interrupts in `mask`.
fn wait(m: &mut Gba, forget: bool, mask: u16) {
    m.bus.wait = mask;
    m.bus.wait_pc = m.cpu.r[15];
    if forget {
        let old = flags(&m.bus);
        set_flags(&mut m.bus, old & !mask);
    }
    m.bus.write16(0x0400_0000 + io::IME, 1);
    if forget || !waited(&mut m.bus) {
        m.bus.halt(false);
    }
}

/// Whether what the game waits for has happened. If so the wait is over.
fn waited(bus: &mut GbaBus) -> bool {
    let (seen, mask) = (flags(bus), bus.wait);
    if seen & mask == 0 {
        return false;
    }
    set_flags(bus, seen & !mask);
    bus.wait = 0;
    true
}

fn flags(bus: &GbaBus) -> u16 {
    u16::from_le_bytes([bus.iwram[IRQ_FLAGS], bus.iwram[IRQ_FLAGS + 1]])
}

fn set_flags(bus: &mut GbaBus, value: u16) {
    bus.iwram[IRQ_FLAGS..IRQ_FLAGS + 2].copy_from_slice(&value.to_le_bytes());
}

fn soft_reset(m: &mut Gba) {
    let to_ram = m.bus.iwram[0x7ffa] != 0;
    m.bus.iwram[0x7e00..].fill(0);
    m.start_cpu(if to_ram { 0x0200_0000 } else { 0x0800_0000 });
    m.bus.wait = 0;
}

fn register_ram_reset(bus: &mut GbaBus, what: u32) {
    if what & 0x01 != 0 {
        bus.ewram.fill(0);
    }
    if what & 0x02 != 0 {
        // The stacks at the end stay.
        bus.iwram[..0x7e00].fill(0);
    }
    if what & 0x04 != 0 {
        bus.palette.fill(0);
    }
    if what & 0x08 != 0 {
        bus.vram.fill(0);
    }
    if what & 0x10 != 0 {
        bus.oam.fill(0);
    }
    if what & 0x40 != 0 {
        bus.reset_sound();
    }
    if what & 0x80 != 0 {
        bus.reset_registers();
    }
    // Whatever was asked, the screen goes blank.
    bus.write16(0x0400_0000 + io::DISPCNT, 0x80);
}

// ---- arithmetic ------------------------------------------------------------

fn divide(m: &mut Gba, a: i32, b: i32) {
    let (quotient, rest) = if b == 0 {
        // The real one would never return for most values.
        (if a < 0 { -1 } else { 1 }, a)
    } else {
        (a.wrapping_div(b), a.wrapping_rem(b))
    };
    m.cpu.r[0] = quotient as u32;
    m.cpu.r[1] = rest as u32;
    m.cpu.r[3] = quotient.unsigned_abs();
}

/// An angle in 1/65536 of a turn from a tangent with 14 fraction bits.
fn arctan(tan: i32) -> i32 {
    let a = -(tan.wrapping_mul(tan) >> 14);
    let sum = [0x390, 0x91c, 0xfb6, 0x16aa, 0x2081, 0x3651, 0xa2f9]
        .into_iter()
        .fold(0xa9, |b: i32, next| (b.wrapping_mul(a) >> 14).wrapping_add(next));
    tan.wrapping_mul(sum) >> 16
}

fn arctan2(x: i16, y: i16) -> u32 {
    let (x, y) = (i32::from(x), i32::from(y));
    let angle = if y == 0 {
        if x >= 0 { 0 } else { 0x8000 }
    } else if x == 0 {
        if y >= 0 { 0x4000 } else { 0xc000 }
    } else if x.abs() >= y.abs() {
        let turn = if x < 0 { 0x8000 } else { 0 };
        turn + arctan((y << 14) / x)
    } else {
        let turn = if y < 0 { 0xc000 } else { 0x4000 };
        turn - arctan((x << 14) / y)
    };
    angle as u32 & 0xffff
}

/// Sine and cosine of an angle whose top byte counts, with 14 fraction bits.
fn sin_cos(angle: u16) -> (i32, i32) {
    let turn = f64::from(angle >> 8) / 256.0 * std::f64::consts::TAU;
    ((turn.sin() * 16384.0).round() as i32, (turn.cos() * 16384.0).round() as i32)
}

/// Scale and turn: PA, PB, PC and PD.
fn matrix(sx: i32, sy: i32, angle: u16) -> [i32; 4] {
    let (sin, cos) = sin_cos(angle);
    [(sx * cos) >> 14, -((sx * sin) >> 14), (sy * sin) >> 14, (sy * cos) >> 14]
}

fn bg_affine(bus: &mut GbaBus, mut src: u32, mut dst: u32, n: u32) {
    for _ in 0..n.min(0x1_0000) {
        let origin = [bus.read32(src) as i32, bus.read32(src + 4) as i32];
        let [cx, cy, sx, sy] = [8, 10, 12, 14].map(|i| i32::from(bus.read16(src + i) as i16));
        let m = matrix(sx, sy, bus.read16(src + 16));
        for (i, v) in m.into_iter().enumerate() {
            bus.write16(dst + 2 * i as u32, v as u16);
        }
        for i in 0..2 {
            let start = origin[i].wrapping_sub(m[2 * i] * cx + m[2 * i + 1] * cy);
            bus.write32(dst + 8 + 4 * i as u32, start as u32);
        }
        (src, dst) = (src.wrapping_add(20), dst.wrapping_add(16));
    }
}

fn object_affine(bus: &mut GbaBus, mut src: u32, mut dst: u32, n: u32, stride: u32) {
    for _ in 0..n.min(0x1_0000) {
        let [sx, sy] = [0, 2].map(|i| i32::from(bus.read16(src + i) as i16));
        for v in matrix(sx, sy, bus.read16(src + 4)) {
            bus.write16(dst, v as u16);
            dst = dst.wrapping_add(stride);
        }
        src = src.wrapping_add(8);
    }
}

// ---- copying and unpacking -------------------------------------------------

fn copy(bus: &mut GbaBus, src: u32, dst: u32, count: u32, words: bool, fill: bool) {
    let size = if words { 4 } else { 2 };
    let (mut src, mut dst) = (src & !(size - 1), dst & !(size - 1));
    for _ in 0..count {
        if words {
            let v = bus.read32(src);
            bus.write32(dst, v);
        } else {
            let v = bus.read16(src);
            bus.write16(dst, v);
        }
        if !fill {
            src = src.wrapping_add(size);
        }
        dst = dst.wrapping_add(size);
    }
}

/// Unpack data with a header word: its size is in the upper 24 bits. Video
/// memory is written in halfwords.
fn unpack(bus: &mut GbaBus, src: u32, dst: u32, halves: bool, method: impl Fn(&mut GbaBus, u32, u32) -> Vec<u8>) {
    let size = bus.read32(src & !3) >> 8;
    let out = method(bus, (src & !3).wrapping_add(4), size);
    if halves {
        for (i, pair) in out.chunks(2).enumerate() {
            let v = u16::from_le_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]);
            bus.write16(dst.wrapping_add(2 * i as u32), v);
        }
    } else {
        for (i, &v) in out.iter().enumerate() {
            bus.write8(dst.wrapping_add(i as u32), v);
        }
    }
}

fn lz77(bus: &mut GbaBus, mut src: u32, size: u32) -> Vec<u8> {
    let size = size as usize;
    let mut out = Vec::with_capacity(size);
    let mut next = |bus: &mut GbaBus| {
        src = src.wrapping_add(1);
        bus.read8(src.wrapping_sub(1))
    };
    while out.len() < size {
        let kinds = next(bus);
        for bit in (0..8).rev() {
            if kinds >> bit & 1 == 0 {
                out.push(next(bus));
            } else {
                // A piece of what came before, perhaps of itself.
                let (a, b) = (usize::from(next(bus)), usize::from(next(bus)));
                let back = (a & 15) << 8 | b;
                for _ in 0..(a >> 4) + 3 {
                    let v = out.len().checked_sub(back + 1).map_or(0, |at| out[at]);
                    out.push(v);
                }
            }
        }
    }
    out.truncate(size);
    out
}

fn run_length(bus: &mut GbaBus, mut src: u32, size: u32) -> Vec<u8> {
    let size = size as usize;
    let mut out = Vec::with_capacity(size);
    let mut next = |bus: &mut GbaBus| {
        src = src.wrapping_add(1);
        bus.read8(src.wrapping_sub(1))
    };
    while out.len() < size {
        let head = next(bus);
        if head & 0x80 != 0 {
            let v = next(bus);
            out.resize(out.len() + usize::from(head & 0x7f) + 3, v);
        } else {
            for _ in 0..=head {
                out.push(next(bus));
            }
        }
    }
    out.truncate(size);
    out
}

fn huffman(bus: &mut GbaBus, src: u32, dst: u32) {
    let src = src & !3;
    let head = bus.read32(src);
    let (bits, size) = (head & 15, head >> 8);
    if !matches!(bits, 1 | 2 | 4 | 8) {
        return;
    }
    let tree = src + 4;
    let root = tree + 1;
    let mut data = tree + (u32::from(bus.read8(tree)) + 1) * 2;
    let (mut written, mut word, mut filled, mut node) = (0, 0u32, 0, root);
    while written < size {
        let stream = bus.read32(data);
        data = data.wrapping_add(4);
        for bit in (0..32).rev() {
            let entry = bus.read8(node);
            let right = stream >> bit & 1;
            let child = (node & !1).wrapping_add(u32::from(entry & 0x3f) * 2 + 2 + right);
            if entry & (0x80 >> right) == 0 {
                node = child;
                continue;
            }
            // A leaf: the next bits of the output.
            word |= (u32::from(bus.read8(child)) & ((1 << bits) - 1)) << filled;
            node = root;
            filled += bits;
            if filled == 32 {
                bus.write32(dst.wrapping_add(written), word);
                (word, filled) = (0, 0);
                written += 4;
                if written >= size {
                    return;
                }
            }
        }
    }
}

/// Widen packed values, adding an offset to those that are not 0 (or to all).
fn unpack_bits(bus: &mut GbaBus, src: u32, dst: u32, info: u32) {
    let len = u32::from(bus.read16(info));
    let (from, to) = (u32::from(bus.read8(info + 2)), u32::from(bus.read8(info + 3)));
    let offset = bus.read32(info + 4);
    if !matches!(from, 1 | 2 | 4 | 8) || !matches!(to, 1 | 2 | 4 | 8 | 16 | 32) {
        return;
    }
    let (mut out, mut filled, mut at) = (0u32, 0, dst & !3);
    for i in 0..len {
        let byte = u32::from(bus.read8(src.wrapping_add(i)));
        for part in (0..8).step_by(from as usize) {
            let mut v = (byte >> part) & ((1 << from) - 1);
            if v != 0 || offset >> 31 != 0 {
                v = v.wrapping_add(offset & 0x7fff_ffff);
            }
            out |= v << filled;
            filled += to;
            if filled == 32 {
                bus.write32(at, out);
                (out, filled, at) = (0, 0, at.wrapping_add(4));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gba::GbaCart;

    fn gba() -> Gba {
        Gba::new(GbaCart::from_image(&[0; 0x200]).unwrap())
    }

    const SRC: u32 = 0x0200_0000;
    const DST: u32 = 0x0200_1000;

    /// Call `number` with `data` at r0 and `DST` in r1.
    fn unpacked(number: u32, data: &[u8], dst: u32) -> Gba {
        let mut m = gba();
        m.bus.ewram[..data.len()].copy_from_slice(data);
        (m.cpu.r[0], m.cpu.r[1]) = (SRC, dst);
        call(&mut m, number);
        m
    }

    fn result(m: &Gba, n: usize) -> &[u8] {
        &m.bus.ewram[0x1000..0x1000 + n]
    }

    #[test]
    fn register_ram_reset_clears_and_blanks() {
        let mut m = gba();
        m.bus.write32(SRC, 0x1234_5678);
        m.bus.write16(0x0400_0000, 0x1140);
        m.cpu.r[0] = 0xff;
        call(&mut m, 1);
        assert_eq!(m.bus.read32(SRC), 0);
        assert_eq!(m.dispcnt(), 0x80);
    }

    #[test]
    fn divides_and_takes_roots() {
        let mut m = gba();
        (m.cpu.r[0], m.cpu.r[1]) = (-100i32 as u32, 7);
        call(&mut m, 6);
        assert_eq!([m.cpu.r[0] as i32, m.cpu.r[1] as i32, m.cpu.r[3] as i32], [-14, -2, 14]);
        (m.cpu.r[0], m.cpu.r[1]) = (7, 100);
        call(&mut m, 7);
        assert_eq!([m.cpu.r[0], m.cpu.r[1], m.cpu.r[3]], [14, 2, 14]);
        m.cpu.r[0] = 1_000_001;
        call(&mut m, 8);
        assert_eq!(m.cpu.r[0], 1000);
    }

    #[test]
    fn angles_all_around() {
        // An eighth of a turn is 0x2000, to within the BIOS's own error.
        for (x, y, want) in [
            (100, 0, 0u32), (100, 100, 0x2000), (0, 100, 0x4000), (-100, 100, 0x6000),
            (-100, 0, 0x8000), (-100, -100, 0xa000), (0, -100, 0xc000), (100, -100, 0xe000),
        ] {
            let got = arctan2(x, y);
            assert!(got.abs_diff(want) < 16, "{x},{y}: {got:#x}, not {want:#x}");
        }
    }

    #[test]
    fn affine_sets_turn_and_scale() {
        let mut m = gba();
        // Twice the size, a quarter turn.
        for (i, v) in [0x80u16, 0x80, 0x4000].into_iter().enumerate() {
            m.bus.write16(SRC + 2 * i as u32, v);
        }
        (m.cpu.r[0], m.cpu.r[1], m.cpu.r[2], m.cpu.r[3]) = (SRC, DST, 1, 8);
        call(&mut m, 0xf);
        let got = [0, 8, 16, 24].map(|i| m.bus.read16(DST + i) as i16);
        assert_eq!(got, [0, -0x80, 0x80, 0]);
        // A background turned about its middle, shown at (120, 80).
        m.bus.write32(SRC, 64 << 8);
        m.bus.write32(SRC + 4, 64 << 8);
        for (i, v) in [120u16, 80, 0x100, 0x100, 0].into_iter().enumerate() {
            m.bus.write16(SRC + 8 + 2 * i as u32, v);
        }
        (m.cpu.r[0], m.cpu.r[1], m.cpu.r[2]) = (SRC, DST, 1);
        call(&mut m, 0xe);
        assert_eq!([0, 2, 4, 6].map(|i| m.bus.read16(DST + i)), [0x100, 0, 0, 0x100]);
        assert_eq!([8, 12].map(|i| m.bus.read32(DST + i) as i32), [(64 - 120) * 256, (64 - 80) * 256]);
    }

    #[test]
    fn lz77_copies_from_its_own_output() {
        // A literal 'A', then six bytes from one back.
        let data = [0x10, 7, 0, 0, 0b0100_0000, b'A', 0x30, 0];
        assert_eq!(result(&unpacked(0x11, &data, DST), 8), b"AAAAAAA\0");
        let m = unpacked(0x12, &data, 0x0600_0000);
        assert_eq!(m.bus.vram[..8], *b"AAAAAAA\0");
    }

    #[test]
    fn run_length_repeats_and_copies() {
        let data = [0x30, 6, 0, 0, 0x01, b'A', b'B', 0x81, b'C'];
        assert_eq!(result(&unpacked(0x14, &data, DST), 7), b"ABCCCC\0");
    }

    #[test]
    fn differences_add_up() {
        assert_eq!(result(&unpacked(0x16, &[0x81, 4, 0, 0, 5, 1, 1, 0xff], DST), 4), [5, 6, 7, 6]);
        let m = unpacked(0x18, &[0x82, 4, 0, 0, 0xff, 0, 1, 0], DST);
        assert_eq!(result(&m, 4), [0xff, 0, 0, 1]);
    }

    #[test]
    fn huffman_follows_the_tree() {
        // 'A' is 0, 'B' is 10 and 'C' is 11: a leaf left of the root, and a
        // node with two leaves right of it.
        let mut data = vec![0x28, 4, 0, 0];
        data.extend([3, 0x80, b'A', 0xc0, b'B', b'C', 0, 0]);
        // A B C A = 0 10 11 0, from the top bit of a word.
        data.extend((0b0101_1000u32 << 24).to_le_bytes());
        assert_eq!(result(&unpacked(0x13, &data, DST), 4), b"ABCA");
    }

    #[test]
    fn bits_widen() {
        let mut m = gba();
        m.bus.ewram[0] = 0b1000_0101;
        m.bus.ewram[0x100..0x108].copy_from_slice(&[1, 0, 1, 4, 2, 0, 0, 0]);
        (m.cpu.r[0], m.cpu.r[1], m.cpu.r[2]) = (SRC, DST, SRC + 0x100);
        call(&mut m, 0x10);
        // Set bits become 1 + 2, clear ones stay 0.
        assert_eq!(m.bus.read32(DST), 0x3000_0303);
    }
}

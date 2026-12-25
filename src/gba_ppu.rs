//! The Game Boy Advance picture: text, affine and bitmap backgrounds,
//! sprites, windows, mosaic and colour effects.
//!
//! Every line is drawn in one go when its HBlank starts, from the registers
//! as they are then. Each layer first makes a row of 15-bit colours. The rows
//! are then laid over each other from the lowest priority up, which leaves the
//! two topmost pixels of every dot for the colour effects.

use crate::gba::io;
use crate::state::{Reader, Writer};

pub const SCREEN_W: usize = 240;
pub const SCREEN_H: usize = 160;

/// A dot where a layer shows nothing.
const CLEAR: u16 = 0x8000;
/// In a sprite's level: half transparent.
const HALF: u16 = 0x100;

type Row = [u16; SCREEN_W];

/// The memory and registers a line is drawn from.
pub struct Video<'a> {
    pub vram: &'a [u8; 0x18000],
    pub palette: &'a [u8; 0x400],
    pub oam: &'a [u8; 0x400],
    pub io: &'a [u16; 0x200],
}

impl Video<'_> {
    #[inline]
    fn reg(&self, off: u32) -> u16 {
        self.io[off as usize / 2]
    }

    /// A palette colour: 0-255 of the backgrounds, 256-511 of sprites.
    #[inline(always)]
    fn colour(&self, i: usize) -> u16 {
        let i = (i * 2) & 0x3fe;
        u16::from_le_bytes([self.palette[i], self.palette[i + 1]]) & 0x7fff
    }

    #[inline(always)]
    fn half(&self, at: usize) -> u16 {
        match self.vram.get(at..at + 2) {
            Some(b) => u16::from_le_bytes([b[0], b[1]]),
            None => 0,
        }
    }
}

/// Colours by number, with [`CLEAR`] for the numbers that show nothing.
struct Colours {
    /// For dots of 8 bits: only number 0 is clear.
    deep: [u16; 256],
    /// For dots of 4 bits: the first of every 16 is clear.
    banks: [[u16; 16]; 16],
}

impl Colours {
    /// Of the backgrounds (`side` 0) or the sprites (1).
    fn new(v: &Video, side: usize) -> Self {
        let mut deep = [0; 256];
        for (c, b) in deep.iter_mut().zip(v.palette[side * 0x200..].as_chunks::<2>().0) {
            *c = u16::from_le_bytes(*b) & 0x7fff;
        }
        let mut banks = [[0; 16]; 16];
        banks.as_flattened_mut().copy_from_slice(&deep);
        for bank in &mut banks {
            bank[0] = CLEAR;
        }
        deep[0] = CLEAR;
        Self { deep, banks }
    }
}

/// The colours of eight dots in a row, from the left; `flip` turns them round.
#[inline(always)]
fn shallow_dots(dots: [u8; 4], bank: &[u16; 16], flip: bool) -> [u16; 8] {
    let dots = u32::from_le_bytes(dots);
    let dots = if flip { (dots >> 4 & 0x0f0f_0f0f | (dots & 0x0f0f_0f0f) << 4).swap_bytes() } else { dots };
    std::array::from_fn(|x| bank[(dots >> (4 * x) & 15) as usize])
}

#[inline(always)]
fn deep_dots(dots: [u8; 8], colours: &[u16; 256], flip: bool) -> [u16; 8] {
    let dots = u64::from_le_bytes(dots);
    let dots = if flip { dots.swap_bytes() } else { dots };
    std::array::from_fn(|x| colours[(dots >> (8 * x) & 255) as usize])
}

/// What the sprites put on a line.
struct Sprites {
    colour: Row,
    /// The priority, 0-3, or 4 where there is no sprite; and [`HALF`] where
    /// it is half transparent.
    level: Row,
    window: [bool; SCREEN_W],
    /// The priorities in use, a bit each.
    used: u8,
    ghosts: bool,
}

pub struct GbaPpu {
    /// 0x00RRGGBB, 240 x 160.
    pub frame: Vec<u32>,
    /// Where BG2 and BG3 read this line's first dot, as 20.8 fixed point.
    pub affine: [[i32; 2]; 2],
}

impl Default for GbaPpu {
    fn default() -> Self {
        Self::new()
    }
}

// Flags above the 15-bit colour while a line is put together.
const FIRST: u32 = 1 << 16;
const SECOND: u32 = 1 << 17;
const GHOST: u32 = 1 << 18;

impl GbaPpu {
    pub fn new() -> Self {
        Self { frame: vec![0; SCREEN_W * SCREEN_H], affine: [[0; 2]; 2] }
    }

    /// Load an affine reference point (`bg` 0 for BG2, `axis` 0 for X) from
    /// its registers.
    pub fn latch(&mut self, regs: &[u16; 0x200], bg: usize, axis: usize) {
        let at = io::BG2X as usize / 2 + bg * 8 + axis * 2;
        let v = u32::from(regs[at]) | u32::from(regs[at + 1]) << 16;
        self.affine[bg][axis] = (v << 4) as i32 >> 4;
    }

    pub fn draw_line(&mut self, y: usize, v: &Video) {
        let out = &mut self.frame[y * SCREEN_W..][..SCREEN_W];
        let dispcnt = v.reg(io::DISPCNT);
        if dispcnt & 0x80 != 0 {
            out.fill(0x00ff_ffff); // forced blank
        } else {
            draw(y, v, dispcnt, &self.affine, out);
        }
        for (bg, at) in self.affine.iter_mut().enumerate() {
            for (axis, p) in at.iter_mut().enumerate() {
                *p = p.wrapping_add(i32::from(v.reg(io::BG2PA + bg as u32 * 16 + 2 + axis as u32 * 4) as i16));
            }
        }
    }

    pub fn save(&self, w: &mut Writer) {
        for v in self.affine.as_flattened() {
            w.u32(*v as u32);
        }
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        for v in self.affine.as_flattened_mut() {
            *v = r.u32()? as i32;
        }
        Ok(())
    }
}

fn draw(y: usize, v: &Video, dispcnt: u16, affine: &[[i32; 2]; 2], out: &mut [u32]) {
    let mode = dispcnt & 7;
    let mut rows = [[CLEAR; SCREEN_W]; 4];
    let colours = Colours::new(v, 0);
    let shown = match mode {
        0 => 0xf,
        1 => 0x7,
        2 => 0xc,
        3..=5 => 0x4,
        _ => 0,
    } & dispcnt >> 8;
    for (bg, row) in rows.iter_mut().enumerate() {
        if shown >> bg & 1 == 0 {
            continue;
        }
        let cnt = v.reg(io::BG0CNT + bg as u32 * 2);
        let mosaic = v.reg(io::MOSAIC);
        let (across, down) = if cnt & 0x40 != 0 { (mosaic & 15, mosaic >> 4 & 15) } else { (0, 0) };
        let back = y % (usize::from(down) + 1);
        if mode == 0 || mode == 1 && bg < 2 {
            text(v, &colours, bg, cnt, y - back, row);
        } else {
            affine_row(v, &colours.deep, mode, dispcnt, bg, cnt, affine[bg - 2], (y, back), row);
        }
        if across > 0 {
            let across = usize::from(across) + 1;
            for x in 0..SCREEN_W {
                row[x] = row[x - x % across];
            }
        }
    }
    let sprites = (dispcnt & 0x1000 != 0).then(|| draw_sprites(y, v, dispcnt));
    let windows = (dispcnt >> 13 != 0).then(|| windows(y, v, dispcnt, sprites.as_ref()));

    let effect = v.reg(io::BLDCNT) >> 6 & 3;
    if effect != 0 || sprites.as_ref().is_some_and(|s| s.ghosts) {
        blended(v, shown, &rows, sprites.as_ref(), windows.as_ref(), out);
        return;
    }
    // Lay the layers over each other, lowest first.
    let mut top = [v.colour(0); SCREEN_W];
    for priority in (0..4).rev() {
        for bg in (0..4).rev() {
            if shown >> bg & 1 == 0 || v.reg(io::BG0CNT + bg * 2) & 3 != priority {
                continue;
            }
            let row = &rows[bg as usize];
            match &windows {
                None => {
                    for (top, &c) in top.iter_mut().zip(row) {
                        *top = if c & CLEAR == 0 { c } else { *top };
                    }
                }
                Some(w) => {
                    for ((top, &c), &w) in top.iter_mut().zip(row).zip(w) {
                        *top = if (c & CLEAR == 0) & (w >> bg & 1 != 0) { c } else { *top };
                    }
                }
            }
        }
        if let Some(s) = sprites.as_ref().filter(|s| s.used >> priority & 1 != 0) {
            let w = windows.as_ref().unwrap_or(&[0x10; SCREEN_W]);
            for (((top, &c), &level), &w) in top.iter_mut().zip(&s.colour).zip(&s.level).zip(w) {
                *top = if (level == priority) & (w & 0x10 != 0) { c } else { *top };
            }
        }
    }
    for (out, c) in out.iter_mut().zip(top) {
        *out = rgb888(u32::from(c));
    }
}

/// Lay the layers over each other and keep the two topmost dots, for the
/// colour effects.
fn blended(v: &Video, shown: u16, rows: &[Row; 4], sprites: Option<&Sprites>, windows: Option<&Row>, out: &mut [u32]) {
    let blend = u32::from(v.reg(io::BLDCNT));
    let tag = |layer: u32| ((blend >> layer & 1) * FIRST) | ((blend >> 8 >> layer & 1) * SECOND);
    let mut top = [u32::from(v.colour(0)) | tag(5); SCREEN_W];
    let mut under = [0; SCREEN_W];
    for priority in (0..4).rev() {
        for bg in (0..4).rev() {
            if shown >> bg & 1 != 0 && v.reg(io::BG0CNT + bg * 2) & 3 == priority {
                let row = &rows[bg as usize];
                let tag = tag(bg);
                match windows {
                    None => {
                        for ((top, under), &c) in top.iter_mut().zip(&mut under).zip(row) {
                            let on = c & CLEAR == 0;
                            *under = if on { *top } else { *under };
                            *top = if on { u32::from(c) | tag } else { *top };
                        }
                    }
                    Some(w) => {
                        for (((top, under), &c), &w) in top.iter_mut().zip(&mut under).zip(row).zip(w) {
                            let on = c & CLEAR == 0 && w >> bg & 1 != 0;
                            *under = if on { *top } else { *under };
                            *top = if on { u32::from(c) | tag } else { *top };
                        }
                    }
                }
            }
        }
        if let Some(s) = sprites.filter(|s| s.used >> priority & 1 != 0) {
            let tag = tag(4);
            let mut lay = |x: usize, seen: bool| {
                let level = s.level[x];
                let on = (level & 7 == priority) & seen;
                let dot = u32::from(s.colour[x]) | u32::from(level & HALF) << 10 | tag;
                under[x] = if on { top[x] } else { under[x] };
                top[x] = if on { dot } else { top[x] };
            };
            match windows {
                None => (0..SCREEN_W).for_each(|x| lay(x, true)),
                Some(w) => (0..SCREEN_W).for_each(|x| lay(x, w[x] & 0x10 != 0)),
            }
        }
    }

    let effect = blend >> 6 & 3;
    let alpha = v.reg(io::BLDALPHA);
    let (eva, evb) = (u32::from(alpha & 31).min(16), u32::from(alpha >> 8 & 31).min(16));
    let evy = u32::from(v.reg(io::BLDY) & 31).min(16);
    let windows = windows.unwrap_or(&[0x20; SCREEN_W]);
    // A half transparent sprite blends whatever the registers say.
    let mut apply = |blend: bool, shade: &dyn Fn(u32) -> u32| {
        for ((top, &u), &w) in top.iter_mut().zip(&under).zip(windows) {
            let t = *top;
            let first = (t & FIRST != 0) & (w & 0x20 != 0);
            let mixed = ((t & GHOST != 0) | (first & blend)) & (u & SECOND != 0);
            if mixed {
                *top = mix(t, eva, u, evb);
            } else if first {
                *top = shade(t);
            }
        }
    };
    match effect {
        2 => apply(false, &|t| mix(t, 16 - evy, 0x7fff, evy)),
        3 => apply(false, &|t| darken(t, evy)),
        _ => apply(effect == 1, &|t| t),
    }
    for (out, c) in out.iter_mut().zip(top) {
        *out = rgb888(c);
    }
}

#[inline(always)]
fn rgb888(c: u32) -> u32 {
    let wide = (c & 0x1f) << 16 | (c & 0x3e0) << 3 | c >> 10 & 0x1f;
    wide << 3 | wide >> 2 & 0x07_0707
}

/// `a` and `b` in sixteenths, each colour no more than full.
#[inline]
fn mix(a: u32, eva: u32, b: u32, evb: u32) -> u32 {
    let part = |shift: u32| (((a >> shift & 31) * eva + (b >> shift & 31) * evb) >> 4).min(31) << shift;
    part(0) | part(5) | part(10)
}

#[inline]
fn darken(a: u32, evy: u32) -> u32 {
    let part = |shift: u32| {
        let v = a >> shift & 31;
        (v - ((v * evy) >> 4)) << shift
    };
    part(0) | part(5) | part(10)
}

/// A bit per layer that each dot may show; bit 5 allows colour effects.
fn windows(y: usize, v: &Video, dispcnt: u16, sprites: Option<&Sprites>) -> Row {
    let (inside, outside) = (v.reg(io::WININ), v.reg(io::WINOUT));
    let mut mask = [outside & 0x3f; SCREEN_W];
    if let Some(s) = sprites.filter(|_| dispcnt & 0x8000 != 0) {
        for (m, &on) in mask.iter_mut().zip(&s.window) {
            if on {
                *m = outside >> 8 & 0x3f;
            }
        }
    }
    // Window 0 goes before 1. An end before the start wraps around.
    for w in [1, 0] {
        let edges = |reg: u32| {
            let r = v.reg(reg + w * 2);
            (usize::from(r >> 8), usize::from(r & 0xff))
        };
        let ((left, right), (top, bottom)) = (edges(io::WIN0H), edges(io::WIN0V));
        let within = if top <= bottom { (top..bottom).contains(&y) } else { y >= top || y < bottom };
        if dispcnt >> (13 + w) & 1 == 0 || !within {
            continue;
        }
        let layers = inside >> (8 * w) & 0x3f;
        let (left, right) = (left.min(SCREEN_W), right.min(SCREEN_W));
        if left <= right {
            mask[left..right].fill(layers);
        } else {
            mask[left..].fill(layers);
            mask[..right].fill(layers);
        }
    }
    mask
}

/// A line of a text background, a tile at a time.
fn text(v: &Video, colours: &Colours, bg: usize, cnt: u16, y: usize, out: &mut Row) {
    let tiles = usize::from(cnt >> 2 & 3) * 0x4000;
    let map = usize::from(cnt >> 8 & 31) * 0x800;
    let (wide, tall) = (cnt & 0x4000 != 0, cnt & 0x8000 != 0);
    let x = usize::from(v.reg(io::BG0HOFS + bg as u32 * 4) & 0x1ff);
    let y = usize::from(v.reg(io::BG0VOFS + bg as u32 * 4)) + y;
    let mut row = map + (y >> 3 & 31) * 64;
    if tall && y & 0x100 != 0 {
        row += if wide { 0x1000 } else { 0x800 };
    }
    // Room for the parts of tiles over both edges.
    let mut line = [CLEAR; SCREEN_W + 16];
    let first = x / 8;
    for (i, out) in line.as_chunks_mut::<8>().0.iter_mut().enumerate().take(31) {
        let column = first + i;
        let block = if wide && column & 32 != 0 { 0x800 } else { 0 };
        let entry = v.half(row + block + (column & 31) * 2);
        let tile = usize::from(entry & 0x3ff);
        let fine = if entry & 0x800 != 0 { !y & 7 } else { y & 7 };
        let flip = entry & 0x400 != 0;
        // Sprite tiles, past the first 64 KiB, are out of reach.
        let vram = &v.vram[..0x10000];
        if cnt & 0x80 != 0 {
            if let Some(dots) = vram.get(tiles + tile * 64 + fine * 8..).and_then(|v| v.first_chunk()) {
                *out = deep_dots(*dots, &colours.deep, flip);
            }
        } else if let Some(dots) = vram.get(tiles + tile * 32 + fine * 4..).and_then(|v| v.first_chunk()) {
            *out = shallow_dots(*dots, &colours.banks[usize::from(entry >> 12)], flip);
        }
    }
    out.copy_from_slice(&line[x % 8..][..SCREEN_W]);
}

/// A line of a turned and scaled background, or of a bitmap. `line` is the
/// line and how many lines above it a mosaic reads.
#[allow(clippy::too_many_arguments)]
fn affine_row(
    v: &Video,
    colours: &[u16; 256],
    mode: u16,
    dispcnt: u16,
    bg: usize,
    cnt: u16,
    start: [i32; 2],
    line: (usize, usize),
    out: &mut Row,
) {
    let param = |i: u32| i32::from(v.reg(io::BG2PA + (bg as u32 - 2) * 16 + i * 2) as i16);
    let (pa, pb, pc, pd) = (param(0), param(1), param(2), param(3));
    let back = line.1 as i32;
    let at = [start[0].wrapping_sub(pb * back), start[1].wrapping_sub(pd * back)];
    let page = if dispcnt & 0x10 != 0 { 0xa000 } else { 0 };
    match mode {
        3 => sample(at, pa, pc, 240, 160, false, out, |x, y| v.half((y * 240 + x) * 2) & 0x7fff),
        4 => sample(at, pa, pc, 240, 160, false, out, |x, y| {
            colours[usize::from(v.vram[page + y * 240 + x])]
        }),
        5 => sample(at, pa, pc, 160, 128, false, out, |x, y| v.half(page + (y * 160 + x) * 2) & 0x7fff),
        _ => {
            let size = 128 << (cnt >> 14);
            let tiles = usize::from(cnt >> 2 & 3) * 0x4000;
            let map = usize::from(cnt >> 8 & 31) * 0x800;
            sample(at, pa, pc, size, size, cnt & 0x2000 != 0, out, |x, y| {
                let tile = v.vram.get(map + y / 8 * (size as usize / 8) + x / 8).copied().unwrap_or(0);
                colours[usize::from(v.vram[tiles + usize::from(tile) * 64 + y % 8 * 8 + x % 8])]
            });
        }
    }
}

/// Walk along a line of a `w` x `h` picture in steps of `pa`, `pc`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn sample(
    at: [i32; 2],
    pa: i32,
    pc: i32,
    w: i32,
    h: i32,
    wrap: bool,
    out: &mut Row,
    dot: impl Fn(usize, usize) -> u16,
) {
    let [mut x, mut y] = at;
    for out in out {
        let (mut px, mut py) = (x >> 8, y >> 8);
        if wrap {
            // Only tiled backgrounds wrap, and their sizes are powers of two.
            (px, py) = (px & (w - 1), py & (h - 1));
        }
        if (0..w).contains(&px) && (0..h).contains(&py) {
            *out = dot(px as usize, py as usize);
        }
        x = x.wrapping_add(pa);
        y = y.wrapping_add(pc);
    }
}

fn draw_sprites(y: usize, v: &Video, dispcnt: u16) -> Sprites {
    let mut s = Sprites {
        colour: [CLEAR; SCREEN_W],
        level: [4; SCREEN_W],
        window: [false; SCREEN_W],
        used: 0,
        ghosts: false,
    };
    let colours = Colours::new(v, 1);
    let tiles = v.vram[0x10000..].first_chunk::<0x8000>().expect("half of 64 KiB");
    const SIZES: [[(i32, i32); 4]; 3] = [
        [(8, 8), (16, 16), (32, 32), (64, 64)],
        [(16, 8), (32, 8), (32, 16), (64, 32)],
        [(8, 16), (8, 32), (16, 32), (32, 64)],
    ];
    let linear = dispcnt & 0x40 != 0;
    let mosaic = v.reg(io::MOSAIC);
    // The chip has only so much time in a line to draw sprites.
    let mut time: i32 = if dispcnt & 0x20 != 0 { 954 } else { 1210 };
    for o in v.oam.as_chunks::<8>().0 {
        let a = [0, 2, 4].map(|i| u16::from_le_bytes([o[i], o[i + 1]]));
        let turned = a[0] & 0x100 != 0;
        let (kind, shape) = (a[0] >> 10 & 3, usize::from(a[0] >> 14));
        // Bit 9 hides a plain sprite and gives a turned one twice the room.
        if !turned && a[0] & 0x200 != 0 || kind == 3 || shape == 3 {
            continue;
        }
        let (w, h) = SIZES[shape][usize::from(a[1] >> 14)];
        let room = i32::from(turned && a[0] & 0x200 != 0);
        let (box_w, box_h) = (w << room, h << room);
        let line = (y as i32 - i32::from(a[0] & 0xff)) & 0xff;
        if line >= box_h {
            continue;
        }
        time -= if turned { 10 + 2 * box_w } else { box_w };
        if time < 0 {
            break;
        }
        let left = (i32::from(a[1]) << 23) >> 23;
        let (from, to) = (left.max(0), (left + box_w).min(SCREEN_W as i32));
        if from >= to {
            continue;
        }
        let (mut line, mut across) = (line, 1);
        if a[0] & 0x1000 != 0 {
            line = (line - y as i32 % (i32::from(mosaic >> 12) + 1)).max(0);
            across = i32::from(mosaic >> 8 & 15) + 1;
        }
        let deep = a[0] & 0x2000 != 0;
        let mut tile = usize::from(a[2] & 0x3ff);
        if dispcnt & 7 >= 3 && tile < 512 {
            continue; // the bitmap is there
        }
        // Tiles are counted in 32 bytes, also those of 64.
        let per_tile = if deep { 2 } else { 1 };
        if deep && !linear {
            tile &= !1;
        }
        let stride = if linear { w as usize / 8 * per_tile } else { 32 };
        let bank = &colours.banks[usize::from(a[2] >> 12)];
        let priority = a[2] >> 10 & 3;
        if kind != 2 {
            s.used |= 1 << priority;
            s.ghosts |= kind == 1;
        }
        let level = priority | if kind == 1 { HALF } else { 0 };
        // The first of the sprites with one priority is in front.
        let put = |colour: &mut u16, old: &mut u16, c: u16| {
            let on = (c & CLEAR == 0) & (priority < *old & 7);
            *colour = if on { c } else { *colour };
            *old = if on { level } else { *old };
        };

        if !turned && across == 1 {
            // Plain: eight dots at a time.
            let (fx, fy) = (a[1] & 0x1000 != 0, a[1] & 0x2000 != 0);
            let line = if fy { h - 1 - line } else { line } as usize;
            let mut row = [CLEAR; 64];
            let columns = w as usize / 8;
            for (i, out) in row.as_chunks_mut::<8>().0.iter_mut().enumerate().take(columns) {
                let column = if fx { columns - 1 - i } else { i };
                let block = (tile + line / 8 * stride + column * per_tile) * 32;
                *out = if deep {
                    let at = (block + line % 8 * 8) & 0x7fff;
                    deep_dots(*tiles[at..].first_chunk().expect("aligned"), &colours.deep, fx)
                } else {
                    let at = (block + line % 8 * 4) & 0x7fff;
                    shallow_dots(*tiles[at..].first_chunk().expect("aligned"), bank, fx)
                };
            }
            let (from, to) = (from as usize, to as usize);
            let row = &row[(from as i32 - left) as usize..];
            if kind == 2 {
                for (window, &c) in s.window[from..to].iter_mut().zip(row) {
                    *window |= c & CLEAR == 0;
                }
            } else {
                for ((colour, old), &c) in s.colour[from..to].iter_mut().zip(&mut s.level[from..to]).zip(row) {
                    put(colour, old, c);
                }
            }
            continue;
        }

        // Where a dot of the box is in the sprite, in 1/256.
        let [pa, pb, pc, pd] = if turned {
            let group = usize::from(a[1] >> 9 & 31) * 32;
            [6, 14, 22, 30].map(|i| i32::from(i16::from_le_bytes([v.oam[group + i], v.oam[group + i + 1]])))
        } else {
            [0x100, 0, 0, 0x100]
        };
        let (fx, fy) = if turned { (0, 0) } else { (a[1] >> 12 & 1, a[1] >> 13 & 1) };
        let (mid_x, mid_y) = (box_w / 2, line - box_h / 2);
        for x in from..to {
            let dx = (x - x % across).max(left) - left - mid_x;
            let (mut px, mut py) = if turned {
                (((pa * dx + pb * mid_y) >> 8) + w / 2, ((pc * dx + pd * mid_y) >> 8) + h / 2)
            } else {
                (dx + mid_x, line)
            };
            if px < 0 || px >= w || py < 0 || py >= h {
                continue;
            }
            if fx != 0 {
                px = w - 1 - px;
            }
            if fy != 0 {
                py = h - 1 - py;
            }
            let (px, py) = (px as usize, py as usize);
            let block = (tile + py / 8 * stride + px / 8 * per_tile) * 32;
            let c = if deep {
                colours.deep[usize::from(tiles[(block + py % 8 * 8 + px % 8) & 0x7fff])]
            } else {
                bank[usize::from(tiles[(block + py % 8 * 4 + px % 8 / 2) & 0x7fff] >> (px % 2 * 4) & 15)]
            };
            let x = x as usize;
            if kind == 2 {
                s.window[x] |= c & CLEAR == 0;
            } else {
                put(&mut s.colour[x], &mut s.level[x], c);
            }
        }
    }
    s
}

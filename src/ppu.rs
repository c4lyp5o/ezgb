//! The Game Boy picture chip: DMG (greens on the LCD) and CGB (15-bit colour).
//!
//! A scanline renderer in the ez house style. The machine advances the dot
//! clock; when the clock enters a visible line the whole line is rendered from
//! the register state (so a raster effect written during HBlank lands on the
//! next line).
//!
//! A line is drawn eight pixels at a time. Background and sprites each make a
//! row of bytes, palette and colour number, and one table turns the winner of
//! the two into 0x00RRGGBB.
//!
//! Timing: 456 dots per line, 154 lines per frame, VBlank from line 144.

use crate::state::{Reader, Writer};

pub const SCREEN_W: usize = 160;
pub const SCREEN_H: usize = 144;
pub const DOTS_PER_LINE: u32 = 456;
pub const LINES_PER_FRAME: u32 = 154;
pub const VBLANK_LINE: u8 = 144;
/// Where OAM scan ends and where HBlank starts.
pub const TRANSFER_DOT: u32 = 80;
pub const HBLANK_DOT: u32 = 252;

/// The four shades of the original green Game Boy's LCD.
pub const DMG_PALETTE: [u32; 4] = [0x9b_bc_0f, 0x8b_ac_0f, 0x30_62_30, 0x0f_38_0f];
/// A switched-off Game Boy Color screen.
const WHITE: u32 = 0xff_ff_ff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    HBlank = 0,
    VBlank = 1,
    Oam = 2,
    Transfer = 3,
}

/// A tile row is two bytes, a bit of each making one pixel. This spreads one
/// of them over eight pixels, the leftmost in the lowest byte.
static SPREAD: [u64; 256] = {
    let mut table = [0; 256];
    let mut b = 0;
    while b < 256 {
        let mut x = 0;
        while x < 8 {
            table[b] |= ((b as u64 >> (7 - x)) & 1) << (8 * x);
            x += 1;
        }
        b += 1;
    }
    table
};
const EACH: u64 = 0x0101_0101_0101_0101;

/// One pixel of a line: colour number (bits 0-1), palette (2-4), and whether
/// the background goes before sprites, or the sprite behind it (7).
const BEHIND: u8 = 0x80;
/// A line with a tile to spare on both sides, so tiles need no clipping.
const ROW: usize = SCREEN_W + 16;

pub struct Ppu {
    /// $8000-$9FFF, two 8 KiB banks (CGB selects with VBK).
    pub vram: [u8; 0x4000],
    /// $FE00-$FE9F (160 bytes of OAM).
    pub oam: [u8; 0xa0],
    pub lcdc: u8,
    pub stat: u8,
    pub scy: u8,
    pub scx: u8,
    pub ly: u8,
    pub lyc: u8,
    pub wy: u8,
    pub wx: u8,
    pub vbk: u8,
    bgp: u8,
    obp: [u8; 2],
    pub cgb: bool,
    /// CGB palette RAM for the background and sprites, 8 palettes of 4
    /// colours of 2 bytes, and the index registers (BCPS, OCPS).
    cram: [[u8; 64]; 2],
    cram_at: [u8; 2],
    pub opri: u8,
    /// The colours in use, 0x00RRGGBB: 32 of the background, 32 of sprites.
    colours: [u32; 64],
    /// Frame output: 0x00RRGGBB, 160x144.
    pub frame: Vec<u32>,
    /// The window's own line counter, and whether LY has met WY this frame.
    window_line: u8,
    window_due: bool,
}

impl Ppu {
    pub fn new(cgb: bool) -> Self {
        let mut p = Self {
            vram: [0; 0x4000],
            oam: [0xff; 0xa0],
            lcdc: 0,
            stat: 0,
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            wy: 0,
            wx: 0,
            vbk: 0,
            bgp: 0,
            obp: [0; 2],
            cgb,
            cram: [[0xff; 64]; 2],
            cram_at: [0; 2],
            opri: 0,
            colours: [0; 64],
            frame: vec![0; SCREEN_W * SCREEN_H],
            window_line: 0,
            window_due: false,
        };
        p.reset();
        p
    }

    pub fn reset(&mut self) {
        self.vram.fill(0);
        self.oam.fill(0xff);
        self.lcdc = 0x91;
        self.stat = 0x85;
        (self.scy, self.scx, self.ly, self.lyc) = (0, 0, 0, 0);
        (self.wy, self.wx, self.vbk, self.opri) = (0, 0, 0, 0);
        (self.bgp, self.obp) = (0xfc, [0xff; 2]);
        self.cram = [[0xff; 64]; 2];
        self.cram_at = [0; 2];
        (self.window_line, self.window_due) = (0, false);
        self.mix_colours();
        self.blank();
    }

    /// The screen with the LCD off.
    pub fn blank(&mut self) {
        let shade = if self.cgb { WHITE } else { DMG_PALETTE[0] };
        self.frame.fill(shade);
    }

    pub fn lcd_enabled(&self) -> bool {
        self.lcdc & 0x80 != 0
    }

    #[inline]
    fn vram_at(&self, addr: u16) -> usize {
        usize::from(self.vbk & 1) * 0x2000 + usize::from(addr & 0x1fff)
    }
    #[inline]
    pub fn vram_read(&self, addr: u16) -> u8 {
        self.vram[self.vram_at(addr)]
    }
    #[inline]
    pub fn vram_write(&mut self, addr: u16, value: u8) {
        self.vram[self.vram_at(addr)] = value;
    }

    // ---- palettes --------------------------------------------------------

    /// BGP, OBP0 and OBP1 ($FF47-$FF49).
    pub fn palette(&self, i: usize) -> u8 {
        [self.bgp, self.obp[0], self.obp[1]][i]
    }

    pub fn set_palette(&mut self, i: usize, value: u8) {
        match i {
            0 => self.bgp = value,
            _ => self.obp[i - 1] = value,
        }
        if !self.cgb {
            self.mix_colours();
        }
    }

    /// The CGB palette index (BCPS, OCPS) and data (BCPD, OCPD) registers, for
    /// the background (0) and sprites (1).
    pub fn cram_index(&self, side: usize) -> u8 {
        self.cram_at[side] | 0x40
    }
    pub fn set_cram_index(&mut self, side: usize, value: u8) {
        self.cram_at[side] = value & 0xbf;
    }
    pub fn cram_read(&self, side: usize) -> u8 {
        self.cram[side][usize::from(self.cram_at[side] & 0x3f)]
    }
    pub fn cram_write(&mut self, side: usize, value: u8) {
        let at = self.cram_at[side];
        let i = usize::from(at & 0x3f);
        self.cram[side][i] = value;
        if at & 0x80 != 0 {
            self.cram_at[side] = 0x80 | (at + 1) & 0x3f;
        }
        if self.cgb {
            let c = &self.cram[side][i & !1..];
            self.colours[side * 32 + i / 2] = rgb555(u16::from_le_bytes([c[0], c[1]]));
        }
    }

    /// Fill the colour table from the palette registers.
    fn mix_colours(&mut self) {
        for i in 0..64 {
            self.colours[i] = if self.cgb {
                let c = &self.cram[i / 32][i % 32 * 2..];
                rgb555(u16::from_le_bytes([c[0], c[1]]))
            } else {
                let palette = match i / 4 {
                    8 => self.obp[0],
                    9 => self.obp[1],
                    _ => self.bgp,
                };
                DMG_PALETTE[usize::from(palette >> (i % 4 * 2) & 3)]
            };
        }
    }

    // ---- timing ----------------------------------------------------------

    pub fn dot_mode(&self, dot: u32) -> Mode {
        if !self.lcd_enabled() {
            Mode::HBlank
        } else if self.ly >= VBLANK_LINE {
            Mode::VBlank
        } else if dot < TRANSFER_DOT {
            Mode::Oam
        } else if dot < HBLANK_DOT {
            Mode::Transfer
        } else {
            Mode::HBlank
        }
    }

    /// Advance to the start of a new visible line: render it in full.
    pub fn start_line(&mut self, y: u8) {
        if y == 0 {
            (self.window_line, self.window_due) = (0, false);
        }
        self.window_due |= self.wy == y;

        let mut bg = [0; ROW];
        let mut sprites = [0; ROW];
        // Bit 0 of LCDC empties a DMG background. On a CGB it only lets every
        // sprite go before it.
        let shown = self.cgb || self.lcdc & 1 != 0;
        if shown {
            self.draw_background(y, &mut bg);
        }
        if self.lcdc & 2 != 0 {
            self.draw_sprites(y, &mut sprites);
        }
        let ranked = if self.lcdc & 1 != 0 { BEHIND } else { 0 };
        let mut colours = self.colours;
        if !shown {
            colours[0] = DMG_PALETTE[0];
        }
        let start = usize::from(y) * SCREEN_W;
        let out = &mut self.frame[start..start + SCREEN_W];
        for ((out, &b), &s) in out.iter_mut().zip(&bg[8..]).zip(&sprites[8..]) {
            let hidden = b & 3 != 0 && (b | s) & ranked != 0;
            let pick = if s != 0 && !hidden { s & 31 | 32 } else { b & 31 };
            *out = colours[usize::from(pick & 63)];
        }
    }

    /// The eight pixels of row `y` of a tile, with `attr` as in a CGB map: the
    /// palette, bank, flips and priority.
    #[inline]
    fn tile_row(&self, tile: usize, y: usize, attr: u8) -> u64 {
        let y = if attr & 0x40 != 0 { y ^ 7 } else { y };
        let at = usize::from(attr >> 3 & 1) * 0x2000 + tile * 16 + y * 2;
        let row = SPREAD[usize::from(self.vram[at])] | SPREAD[usize::from(self.vram[at + 1])] << 1;
        if attr & 0x20 != 0 { row.swap_bytes() } else { row }
    }

    /// Tiles from row `y` of the map at `map`, from its column `column` on,
    /// into `out`.
    fn draw_tiles(&self, map: usize, y: usize, column: usize, out: &mut [u8]) {
        let row = map + y / 8 * 32;
        for (i, out) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let at = row + (column + i) % 32;
            let number = self.vram[at];
            let attr = if self.cgb { self.vram[0x2000 + at] } else { 0 };
            // LCDC bit 4: tiles 0-255 from $8000, or -128-127 around $9000.
            let tile = if self.lcdc & 0x10 != 0 {
                usize::from(number)
            } else {
                (256 + i32::from(number as i8)) as usize
            };
            let extra = u64::from((attr & 7) << 2 | attr & BEHIND) * EACH;
            out.copy_from_slice(&(self.tile_row(tile, y % 8, attr) | extra).to_le_bytes());
        }
    }

    fn draw_background(&mut self, y: u8, out: &mut [u8; ROW]) {
        let map = |bit: u8| if self.lcdc & bit != 0 { 0x1c00 } else { 0x1800 };
        // Where the window starts in `out`: WX 7 is the left edge.
        let window = self.lcdc & 0x20 != 0 && self.window_due && self.wx < 167;
        let start = usize::from(self.wx) + 1;
        if !window || start > 8 {
            let left = 8 - usize::from(self.scx % 8);
            let y = usize::from(self.scy.wrapping_add(y));
            self.draw_tiles(map(8), y, usize::from(self.scx / 8), &mut out[left..left + 168]);
        }
        if window {
            // Whole tiles, the last one perhaps past the right edge.
            let end = start + (ROW - 8 - start).next_multiple_of(8);
            let mut line = [0; ROW + 8];
            self.draw_tiles(map(0x40), usize::from(self.window_line), 0, &mut line[start..end]);
            out[start..].copy_from_slice(&line[start..ROW]);
            self.window_line += 1;
        }
    }

    fn draw_sprites(&self, y: u8, out: &mut [u8; ROW]) {
        let height: u8 = if self.lcdc & 4 != 0 { 16 } else { 8 };
        // The first ten on this line, in OAM order.
        let mut picked = [(0, 0, 0); 10];
        let mut n = 0;
        for (i, s) in self.oam.as_chunks::<4>().0.iter().enumerate() {
            let row = y.wrapping_add(16).wrapping_sub(s[0]);
            if row < height {
                picked[n] = (s[1], i, row);
                n += 1;
                if n == picked.len() {
                    break;
                }
            }
        }
        // A DMG, or a CGB asked to by OPRI, puts the leftmost in front; a CGB
        // goes by OAM order.
        if !self.cgb || self.opri & 1 != 0 {
            picked[..n].sort_unstable();
        }
        for &(x, i, row) in &picked[..n] {
            let x = usize::from(x);
            if x == 0 || x >= SCREEN_W + 8 {
                continue;
            }
            let (tile, flags) = (self.oam[i * 4 + 2], self.oam[i * 4 + 3]);
            let row = if flags & 0x40 != 0 { height - 1 - row } else { row };
            let tile = if height == 16 { tile & 0xfe | row >> 3 } else { tile };
            let (bank, palette) = if self.cgb { (flags & 8, flags & 7) } else { (0, flags >> 4 & 1) };
            let new = self.tile_row(usize::from(tile), usize::from(row & 7), flags & 0x20 | bank);
            // Opaque pixels only, and only where no sprite before drew.
            let solid = |pixels: u64| ((pixels | pixels >> 1) & EACH) * 0xff;
            let new = (new | (u64::from(palette << 2 | flags & BEHIND) * EACH)) & solid(new);
            let out: &mut [u8; 8] = (&mut out[x..x + 8]).try_into().unwrap();
            let old = u64::from_le_bytes(*out);
            *out = (old | new & !solid(old)).to_le_bytes();
        }
    }

    // ---- save states -----------------------------------------------------

    pub fn save(&self, w: &mut Writer) {
        w.bytes(&self.vram);
        w.bytes(&self.oam);
        w.bytes(&[self.lcdc, self.stat, self.scy, self.scx, self.ly, self.lyc, self.wy, self.wx]);
        w.bytes(&[self.vbk, self.opri, self.bgp, self.obp[0], self.obp[1]]);
        for side in 0..2 {
            w.bytes(&self.cram[side]);
            w.u8(self.cram_at[side]);
        }
        w.u8(self.window_line);
        w.bool(self.window_due);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.vram.copy_from_slice(r.bytes(0x4000)?);
        self.oam.copy_from_slice(r.bytes(0xa0)?);
        let [obp0, obp1] = &mut self.obp;
        for reg in [
            &mut self.lcdc, &mut self.stat, &mut self.scy, &mut self.scx, &mut self.ly,
            &mut self.lyc, &mut self.wy, &mut self.wx, &mut self.vbk, &mut self.opri,
            &mut self.bgp, obp0, obp1,
        ] {
            *reg = r.u8()?;
        }
        self.ly %= LINES_PER_FRAME as u8;
        for side in 0..2 {
            self.cram[side].copy_from_slice(r.bytes(64)?);
            self.cram_at[side] = r.u8()?;
        }
        self.window_line = r.u8()?.min(SCREEN_H as u8);
        self.window_due = r.bool()?;
        self.mix_colours();
        Ok(())
    }
}

/// A CGB 15-bit colour (BGR555) to 0x00RRGGBB, expanding 5 bits to 8.
#[inline]
pub fn rgb555(c: u16) -> u32 {
    let widen = |v: u16| u32::from(v & 0x1f) << 3 | u32::from(v & 0x1f) >> 2;
    widen(c) << 16 | widen(c >> 5) << 8 | widen(c >> 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tile `n` is colour `n % 4` all over, for the first eight; map 0 is all
    /// tile 0.
    fn ppu(cgb: bool) -> Ppu {
        let mut p = Ppu::new(cgb);
        p.lcdc = 0x93; // LCD, tiles at $8000, sprites, background
        p.set_palette(0, 0xe4);
        p.set_palette(1, 0xe4);
        p.set_palette(2, 0x1b);
        p.oam.fill(0);
        for tile in 0..8 {
            for y in 0..8 {
                p.vram[tile * 16 + y * 2] = if tile & 1 != 0 { 0xff } else { 0 };
                p.vram[tile * 16 + y * 2 + 1] = if tile & 2 != 0 { 0xff } else { 0 };
            }
        }
        for side in 0..2 {
            p.set_cram_index(side, 0x80);
            for i in 0..32u16 {
                // Every colour its own: sprites have bit 10 set.
                for b in (i | (side as u16) << 10).to_le_bytes() {
                    p.cram_write(side, b);
                }
            }
        }
        p
    }

    fn sprite(p: &mut Ppu, i: usize, x: u8, tile: u8, flags: u8) {
        p.oam[i * 4..i * 4 + 4].copy_from_slice(&[16, x + 8, tile, flags]);
    }

    const G: [u32; 4] = DMG_PALETTE;

    #[test]
    fn scroll_moves_the_background_by_pixels() {
        let mut p = ppu(false);
        p.vram[0x1802] = 3; // column 2
        p.scx = 11;
        p.start_line(0);
        let dark: Vec<usize> = (0..SCREEN_W).filter(|&x| p.frame[x] == G[3]).collect();
        assert_eq!(dark, (5..13).collect::<Vec<_>>());
        p.scx = 250; // wraps
        p.start_line(0);
        assert_eq!((p.frame[21], p.frame[22], p.frame[30]), (G[0], G[3], G[0]));
    }

    #[test]
    fn the_window_shows_left_of_wx_7_and_keeps_its_own_lines() {
        let mut p = ppu(false);
        p.lcdc |= 0x60; // window on, map 1
        p.vram[0x1c00] = 1;
        p.vram[0x1c20] = 2;
        (p.wy, p.wx) = (1, 3); // starts four pixels off the left edge
        p.start_line(0);
        assert_eq!(p.frame[0], G[0], "not yet");
        p.start_line(1);
        assert_eq!((p.frame[163], p.frame[164]), (G[1], G[0]));
        // Hidden for a line, it does not count that line.
        p.lcdc &= !0x20;
        p.start_line(2);
        p.lcdc |= 0x20;
        for y in 3..10 {
            p.start_line(y);
        }
        assert_eq!((p.frame[9 * 160], p.window_line), (G[1], 8));
        p.start_line(10);
        assert_eq!(p.frame[10 * 160], G[2], "the second row of tiles");
    }

    #[test]
    fn sprite_order_is_by_x_on_a_dmg_and_by_oam_on_a_cgb() {
        for (cgb, opri, front) in [(false, 0, 1), (true, 0, 2), (true, 1, 1)] {
            let mut p = ppu(cgb);
            p.opri = opri;
            sprite(&mut p, 0, 24, 2, 0);
            sprite(&mut p, 1, 20, 1, 0);
            p.start_line(0);
            assert_eq!(p.frame[25], p.colours[32 + front], "cgb {cgb}, OPRI {opri}");
        }
    }

    #[test]
    fn a_sprite_behind_goes_by_the_colour_number_not_the_shade() {
        let mut p = ppu(false);
        p.set_palette(0, 0x00); // every background colour looks white
        p.vram[0x1801] = 1;
        sprite(&mut p, 0, 4, 3, BEHIND);
        p.start_line(0);
        assert_eq!((p.frame[5], p.frame[9]), (G[3], G[0]));
    }

    #[test]
    fn cgb_map_attributes() {
        let mut p = ppu(true);
        p.vram[0x1800] = 1;
        p.vram[0x3800] = 0x85; // before sprites, palette 5
        sprite(&mut p, 0, 0, 2, 0);
        p.start_line(0);
        assert_eq!(p.frame[0], p.colours[5 * 4 + 1]);
        p.lcdc &= !1; // the background no longer ranks
        p.start_line(0);
        assert_eq!(p.frame[0], p.colours[32 + 2]);
        // Flips and the second bank.
        p.lcdc &= !2;
        p.vram[0x2000 + 16] = 0x80;
        p.vram[0x3800] = 0x08;
        for (attr, y, x) in [(0x08, 0, 0), (0x28, 0, 7), (0x48, 7, 0), (0x68, 7, 7)] {
            p.vram[0x3800] = attr;
            p.start_line(y);
            let row = &p.frame[usize::from(y) * 160..][..8];
            let lit: Vec<usize> = (0..8).filter(|&x| row[x] == p.colours[1]).collect();
            assert_eq!(lit, [x], "{attr:#x}");
        }
    }

    #[test]
    fn palette_data_needs_no_auto_increment() {
        let mut p = ppu(true);
        p.set_cram_index(0, 0x03);
        p.cram_write(0, 0x7f);
        assert_eq!((p.cram_index(0), p.cram_read(0)), (0x43, 0x7f));
        p.set_cram_index(0, 0xbf);
        p.cram_write(0, 0x12);
        assert_eq!(p.cram_index(0), 0xc0, "wraps to 0");
    }

    #[test]
    fn ten_sprites_a_line() {
        let mut p = ppu(false);
        for i in 0..12 {
            sprite(&mut p, i, i as u8 * 10, 3, 0);
        }
        p.start_line(0);
        assert_eq!((p.frame[90], p.frame[100]), (G[3], G[0]));
    }
}

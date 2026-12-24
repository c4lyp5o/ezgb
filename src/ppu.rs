//! The Game Boy picture chip: DMG (greens on the LCD) and CGB (15-bit colour).
//!
//! A scanline renderer in the ez house style. The machine advances the dot
//! clock; when the clock enters a visible line the whole line is rendered from
//! the register state (so a raster effect written during HBlank lands on the
//! next line), and the sprite pass is run right after the background.
//!
//! Timing: 456 dots per line, 154 lines per frame, VBlank from line 144.
//! Mode 2 (OAM) and mode 3 (Transfer) cover the line; the machine exposes
//! them through STAT.

pub const SCREEN_W: usize = 160;
pub const SCREEN_H: usize = 144;
pub const DOTS_PER_LINE: u32 = 456;
pub const LINES_PER_FRAME: u32 = 154;
pub const VBLANK_LINE: u8 = 144;

/// The four shades of the original green Game Boy's LCD.
pub const DMG_PALETTE: [u32; 4] = [0x9b_bc_0f, 0x8b_ac_0f, 0x30_62_30, 0x0f_38_0f];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    HBlank = 0,
    VBlank = 1,
    Oam = 2,
    Transfer = 3,
}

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
    pub bgp: u8,
    pub obp0: u8,
    pub obp1: u8,
    pub wy: u8,
    pub wx: u8,
    pub vbk: u8,
    /// Set for a DMG run: the 4-shade green palette and BGP mapping.
    pub dmg_mode: bool,
    /// CGB palette RAM: 64 bytes each, as 8 palettes x 4 colours (RGB555).
    pub bg_cram: [[u16; 4]; 8],
    pub obj_cram: [[u16; 4]; 8],
    pub bg_cram_addr: u8,
    pub obj_cram_addr: u8,
    pub opri: u8,
    /// Frame output: 0x00RRGGBB, 160x144.
    pub frame: Vec<u32>,
    /// The four DMG shades after BGP (the LCD's green ramp).
    pub palette: [u32; 4],
    pub frame_count: u64,
    /// The window's internal line counter (reset at frame start).
    window_line: u8,
    /// Per-line scratch: the rendered background colours (index 0 = transparent
    /// for sprites) and the line being drawn.
    line: [u32; SCREEN_W],
    bg_shade: [u8; SCREEN_W],
}

impl Ppu {
    pub fn new(cgb: bool) -> Self {
        let palette = if cgb { [0xffff_ffff, 0xffaa_aaaa, 0xff55_5555, 0xff00_0000] } else { DMG_PALETTE };
        Self {
            vram: [0; 0x4000],
            oam: [0xff; 0xa0],
            lcdc: 0,
            stat: 0x85,
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            bgp: 0xfc,
            obp0: 0xff,
            obp1: 0xff,
            wy: 0,
            wx: 0,
            vbk: 0,
            dmg_mode: !cgb,
            bg_cram: [[0; 4]; 8],
            obj_cram: [[0; 4]; 8],
            bg_cram_addr: 0,
            obj_cram_addr: 0,
            opri: 0,
            frame: vec![0xffff_ffff; SCREEN_W * SCREEN_H],
            palette,
            frame_count: 0,
            window_line: 0,
            line: [0xffff_ffff; SCREEN_W],
            bg_shade: [0; SCREEN_W],
        }
    }

    pub fn reset(&mut self) {
        self.lcdc = 0x91;
        self.stat = 0x85;
        self.scy = 0;
        self.scx = 0;
        self.ly = 0;
        self.lyc = 0;
        self.bgp = 0xfc;
        self.obp0 = 0xff;
        self.obp1 = 0xff;
        self.wy = 0;
        self.wx = 0;
        self.vbk = 0;
        self.window_line = 0;
        self.frame.fill(0xffff_ffff);
        if self.dmg_mode {
            self.palette = DMG_PALETTE;
            self.bg_cram = [[0; 4]; 8];
            self.obj_cram = [[0; 4]; 8];
        }
    }

    pub fn lcd_enabled(&self) -> bool {
        self.lcdc & 0x80 != 0
    }

    #[inline]
    pub fn vram_read(&self, addr: u16) -> u8 {
        let bank = if self.vbk & 1 != 0 { 0x2000 } else { 0 };
        self.vram[bank + ((addr - 0x8000) as usize & 0x1fff)]
    }
    #[inline]
    pub fn vram_write(&mut self, addr: u16, value: u8) {
        let bank = if self.vbk & 1 != 0 { 0x2000 } else { 0 };
        self.vram[bank + ((addr - 0x8000) as usize & 0x1fff)] = value;
    }
    #[inline]
    pub fn oam_read(&self, addr: u16) -> u8 {
        self.oam[((addr - 0xfe00) as usize) & 0xff]
    }
    #[inline]
    pub fn oam_write(&mut self, addr: u16, value: u8) {
        self.oam[((addr - 0xfe00) as usize) & 0xff] = value;
    }

    /// Read a two-byte tile row from bank `bank` (0 or 1).
    #[inline]
    fn tile_row(&self, bank: usize, tile: usize, row: usize) -> u16 {
        let off = bank * 0x2000 + tile * 16 + row * 2;
        let lo = self.vram[off] as u16;
        let hi = self.vram[off + 1] as u16;
        lo | (hi << 8)
    }

    pub fn dot_mode(&self, dot: u32) -> Mode {
        if !self.lcd_enabled() {
            return Mode::HBlank;
        }
        if self.ly >= VBLANK_LINE {
            Mode::VBlank
        } else if dot < 80 {
            Mode::Oam
        } else if dot < 252 {
            Mode::Transfer
        } else {
            Mode::HBlank
        }
    }

    /// Advance to the start of a new visible line: render it in full.
    pub fn start_line(&mut self, y: usize) {
        if y == 0 {
            self.window_line = 0;
        }
        if !self.lcd_enabled() {
            self.line.fill(0xffff_ffff);
            self.commit(y);
            return;
        }
        self.render_bg(y);
        self.render_sprites(y);
        self.commit(y);
    }

    fn commit(&mut self, y: usize) {
        let row = y * SCREEN_W;
        self.frame[row..row + SCREEN_W].copy_from_slice(&self.line);
    }

    fn render_bg(&mut self, y: usize) {
        let bg_enable = self.lcdc & 0x01 != 0;
        let window_enable = self.lcdc & 0x20 != 0;
        let win_displaying = window_enable && self.wy <= y as u8 && self.wx < 167;
        let bg_map = if self.lcdc & 0x08 != 0 { 0x1c00 } else { 0x1800 };
        let win_map = if self.lcdc & 0x40 != 0 { 0x1c00 } else { 0x1800 };
        let tile_data_zero = self.lcdc & 0x10 != 0; // $8000 unsigned
        let cgb = !self.dmg_mode;

        if !bg_enable {
            // DMG: white; CGB: BG palette 0 colour 0.
            let c = if cgb { rgb555(self.bg_cram[0][0]) } else { 0xffff_ffff };
            self.line.fill(c);
            self.bg_shade.fill(0);
            return;
        }

        for x in 0..SCREEN_W {
            let win_x = self.wx.wrapping_sub(7) as usize;
            let (map_base, map_x, map_y, win) = if win_displaying && x >= win_x {
                (win_map, x - win_x, self.window_line as usize, true)
            } else {
                (bg_map, (self.scx as usize + x) & 0xff, (self.scy as usize + y) & 0xff, false)
            };
            let map_index = map_base + (map_y / 8) * 32 + (map_x / 8);
            let map_byte = self.vram[map_index];
            // CGB attributes live in VRAM bank 1 at the same offset.
            let attr = if cgb { self.vram[0x2000 + map_index] } else { 0 };
            let tile = if tile_data_zero {
                map_byte as usize
            } else if map_byte < 128 {
                256 + map_byte as usize
            } else {
                map_byte as usize - 128
            };
            let bank = if cgb { ((attr >> 3) & 1) as usize } else { 0 };
            let mut fine_y = map_y & 7;
            if attr & 0x40 != 0 {
                fine_y = 7 - fine_y;
            }
            let r = self.tile_row(bank, tile, fine_y);
            let mut bit = 7 - (map_x & 7);
            if attr & 0x20 != 0 {
                bit = map_x & 7;
            }
            let ci = (((r >> bit) & 1) | (((r >> (bit + 8)) & 1) << 1)) as usize;

            if cgb {
                let pal = (attr & 7) as usize;
                let colour = self.bg_cram[pal][ci];
                self.line[x] = rgb555(colour);
                self.bg_shade[x] = if ci == 0 { 0 } else { 1 };
            } else {
                let shade = (self.bgp >> (ci * 2)) & 3;
                self.line[x] = self.palette[shade as usize];
                self.bg_shade[x] = shade;
            }
            let _ = win;
        }
        if win_displaying {
            self.window_line = self.window_line.wrapping_add(1);
        }
    }

    fn render_sprites(&mut self, y: usize) {
        if self.lcdc & 0x02 == 0 {
            return;
        }
        let tall = self.lcdc & 0x04 != 0;
        let height: usize = if tall { 16 } else { 8 };
        let mut picked: [(usize, usize); 10] = [(0, 0); 10];
        // (oam index, distance from top) in scan order.
        let mut n = 0usize;
        for i in 0..40 {
            let sy = self.oam[i * 4] as i32 - 16;
            if (y as i32) >= sy && (y as i32) < sy + height as i32 {
                picked[n] = (i, (y as i32 - sy) as usize);
                n += 1;
                if n == 10 {
                    break;
                }
            }
        }
        // CGB priority mode: lower X wins. DMG and CGB with OPRI.0: lower OAM
        // index wins. Draw in reverse priority so the winner is written last.
        let cgb = !self.dmg_mode;
        if cgb && self.opri & 1 == 0 {
            // Sort by X ascending, then OAM index ascending, so reverse draw
            // ends with the smallest X on top.
            picked[..n].sort_by_key(|&(i, _)| (self.oam[i * 4 + 1], i));
        }
        for &(i, row0) in picked[..n].iter().rev() {
            let o = i * 4;
            let x0 = self.oam[o + 1] as i32 - 8;
            let tile0 = self.oam[o + 2] as usize;
            let flags = self.oam[o + 3];
            let mut row = row0;
            if flags & 0x40 != 0 {
                row = height - 1 - row;
            }
            let mut tile = tile0;
            if tall {
                tile &= 0xfe;
                if row >= 8 {
                    tile += 1;
                    row -= 8;
                }
            }
            let bank = if cgb && flags & 0x08 != 0 { 1 } else { 0 };
            let r = self.tile_row(bank, tile, row);
            for px in 0..8i32 {
                let x = x0 + px;
                if !(0..SCREEN_W as i32).contains(&x) {
                    continue;
                }
                let bit = if flags & 0x20 != 0 { px as usize } else { 7 - px as usize };
                let ci = (((r >> bit) & 1) | (((r >> (bit + 8)) & 1) << 1)) as usize;
                if ci == 0 {
                    continue;
                }
                if flags & 0x80 != 0 && self.bg_shade[x as usize] != 0 {
                    continue;
                }
                let colour = if cgb {
                    rgb555(self.obj_cram[(flags & 7) as usize][ci])
                } else {
                    let pal = if flags & 0x10 != 0 { self.obp1 } else { self.obp0 };
                    let shade = (pal >> (ci * 2)) & 3;
                    self.palette[shade as usize]
                };
                self.line[x as usize] = colour;
            }
        }
    }
}

/// A CGB 15-bit colour (BGR555) to 0x00RRGGBB, expanding 5 bits to 8.
#[inline]
pub fn rgb555(c: u16) -> u32 {
    let r = (c & 0x1f) as u32;
    let g = ((c >> 5) & 0x1f) as u32;
    let b = ((c >> 10) & 0x1f) as u32;
    let r = (r << 3) | (r >> 2);
    let g = (g << 3) | (g >> 2);
    let b = (b << 3) | (b >> 2);
    (r << 16) | (g << 8) | b
}

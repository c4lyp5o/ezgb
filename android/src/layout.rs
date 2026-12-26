//! Where everything goes on the screen, and what a touch presses. Plain
//! geometry, so it is tested on the desktop.

use ezgb::console::Pad;
use ezgb::gba::{SCREEN_H, SCREEN_W, key};

/// The canvas is the screen divided by a whole number, so text and
/// controls keep a sensible size and the system scales it up evenly.
const CANVAS_SHORT_SIDE: usize = 540;
/// Rows between the status bar and the picture.
const GAP: usize = 8;

/// The canvas size for a `screen_w` x `screen_h` window.
pub fn canvas_size(screen_w: usize, screen_h: usize) -> (usize, usize) {
    let short = screen_w.min(screen_h).max(1);
    let k = (short / CANVAS_SHORT_SIDE).max(1);
    ((screen_w / k).max(SCREEN_W), (screen_h / k).max(SCREEN_H))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub x: f32,
    pub y: f32,
    pub r: f32,
}

impl Circle {
    /// Whether (x, y) is within `reach` radii of the centre.
    fn reaches(&self, x: f32, y: f32, reach: f32) -> bool {
        let (dx, dy) = (x - self.x, y - self.y);
        dx * dx + dy * dy <= (self.r * reach) * (self.r * reach)
    }
}

/// A rounded button: L, R, Select, Start, the menu button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pill {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
}

impl Pill {
    /// Hit test with `slack` extra pixels all round (fingers are blunt).
    fn hit(&self, x: f32, y: f32, slack: f32) -> bool {
        x >= self.x as f32 - slack
            && x < (self.x + self.w as i32) as f32 + slack
            && y >= self.y as f32 - slack
            && y < (self.y + self.h as i32) as f32 + slack
    }
}

/// The screen's arrangement for one canvas size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub canvas: (usize, usize),
    /// The size of the console's own picture.
    pub size: (usize, usize),
    /// Rows at the top to keep clear, in portrait.
    pub above: usize,
    /// The console has L and R (the Game Boy Advance).
    pub shoulders: bool,
    /// The game picture: top-left corner and whole-number scale.
    pub game: (i32, i32),
    pub scale: usize,
    pub dpad: Circle,
    pub a: Circle,
    pub b: Circle,
    /// The shoulder buttons.
    pub l: Pill,
    pub r: Pill,
    pub select: Pill,
    pub start: Pill,
    pub menu: Pill,
    /// The speed button: normal, x2, x4, x8.
    pub fast: Pill,
}

impl Layout {
    /// For a picture of `size`; the wider one, the Game Boy Advance's, comes
    /// with L and R. In portrait the picture starts below the `top` rows, where
    /// the status bar and the camera are.
    pub fn new((cw, ch): (usize, usize), size: (usize, usize), top: usize) -> Self {
        let landscape = cw > ch;
        let (w, h) = size;
        let above = if landscape || top == 0 { 0 } else { (top + GAP).min(ch / 8) };
        // The picture: as large as fits (whole steps), above the controls
        // in portrait, centred between them in landscape. Wide pictures leave
        // room for thumbs on both sides.
        let scale = if landscape {
            (ch / h).min(cw.saturating_sub(ch * 2 / 5) / w)
        } else {
            (cw / w).min((ch / 2).min(ch - above) / h)
        }
        .clamp(1, 8);
        let (gw, gh) = (w * scale, h * scale);
        let gx = (cw.saturating_sub(gw) / 2) as i32;
        let gy = if landscape { ch.saturating_sub(gh) / 2 } else { above } as i32;

        // The area the controls sit in.
        let (zx, zy, zw, zh) = if landscape {
            (0.0, 0.0, cw as f32, ch as f32)
        } else {
            (0.0, (above + gh) as f32, cw as f32, (ch - above - gh) as f32)
        };
        let unit = if landscape { zh.min(zw * 0.5) } else { zw.min(zh * 1.6) };
        let mut dpad_r = (unit * 0.2).clamp(40.0, 120.0);
        let mut button_r = (unit * 0.09).clamp(22.0, 60.0);
        if landscape {
            // Keep the controls beside the picture where the sides allow.
            let side = gx as f32;
            dpad_r = dpad_r.min(side / 2.4).max(40.0);
            button_r = button_r.min((side - dpad_r * 0.35) / 4.4).max(22.0);
        }
        let margin = dpad_r * 0.35;

        // The D-pad on the left; on the right B and A, on a slope as on the
        // consoles.
        let cy = zy + zh * if landscape { 0.6 } else { 0.47 };
        let dpad = Circle { x: zx + margin + dpad_r, y: cy, r: dpad_r };
        let (dx, dy) = (button_r * 1.15, button_r * 0.5);
        let mid = (zx + zw - margin - button_r - dx, cy);
        let a = Circle { x: mid.0 + dx, y: mid.1 - dy, r: button_r };
        let b = Circle { x: mid.0 - dx, y: mid.1 + dy, r: button_r };

        let pill_h = (button_r * 0.9) as usize;
        let pill_w = (button_r * 2.6) as usize;
        let (select, start) = if landscape {
            // Under the D-pad and under the A/B pair.
            let y = (zy + zh - margin) as i32 - pill_h as i32;
            let under = |cx: f32| Pill { x: cx as i32 - pill_w as i32 / 2, y, w: pill_w, h: pill_h };
            (under(dpad.x), under(mid.0))
        } else {
            let y = (zy + zh * 0.85) as i32 - pill_h as i32 / 2;
            let middle = (zx + zw * 0.5) as i32;
            let gap = (button_r * 0.5) as i32;
            (
                Pill { x: middle - gap / 2 - pill_w as i32, y, w: pill_w, h: pill_h },
                Pill { x: middle + gap / 2, y, w: pill_w, h: pill_h },
            )
        };
        // Menu top right, speed top left: of the screen in landscape, of the
        // control area in portrait.
        let (left, right, row) = if landscape {
            (margin as i32 / 2, cw as i32 - margin as i32 / 2, margin as i32 / 2)
        } else {
            (zx as i32 + margin as i32 / 2, (zx + zw) as i32 - margin as i32 / 2, zy as i32 + margin as i32 / 2)
        };
        let menu = Pill { x: right - pill_w as i32, y: row, w: pill_w, h: pill_h };
        let fast = Pill { x: left, y: row, w: pill_w, h: pill_h };
        // L and R under them, at the outer edges like the real ones.
        let below = row + (pill_h as f32 * 1.35) as i32;
        let l = Pill { y: below, ..fast };
        let r = Pill { y: below, ..menu };
        Layout { canvas: (cw, ch), size, above, shoulders: w == SCREEN_W, game: (gx, gy), scale, dpad, a, b, l, r, select, start, menu, fast }
    }

    /// The buttons a finger at (x, y) presses.
    pub fn buttons_at(&self, x: f32, y: f32) -> Pad {
        let mut pressed = 0;
        if self.dpad.reaches(x, y, 1.35) {
            let (dx, dy) = (x - self.dpad.x, y - self.dpad.y);
            // A small dead centre; otherwise eight directions, a diagonal
            // when the finger is well off both axes.
            if dx.hypot(dy) > self.dpad.r * 0.18 {
                let (ax, ay) = (dx.abs(), dy.abs());
                if ax > ay * 0.45 {
                    pressed |= if dx > 0.0 { key::RIGHT } else { key::LEFT };
                }
                if ay > ax * 0.45 {
                    pressed |= if dy > 0.0 { key::DOWN } else { key::UP };
                }
            }
        }
        // Neighbours reach far enough that a finger between them presses both.
        for (c, bit) in [(self.a, key::A), (self.b, key::B)] {
            if c.reaches(x, y, 1.3) {
                pressed |= bit;
            }
        }
        let slack = self.a.r * 0.3;
        if self.select.hit(x, y, slack) {
            pressed |= key::SELECT;
        }
        if self.start.hit(x, y, slack) {
            pressed |= key::START;
        }
        // L and R sit right under other buttons: no slack, or one touch
        // would do two things.
        if self.shoulders && self.l.hit(x, y, 0.0) {
            pressed |= key::L;
        }
        if self.shoulders && self.r.hit(x, y, 0.0) {
            pressed |= key::R;
        }
        pressed
    }

    /// Whether (x, y) is on the menu button.
    pub fn on_menu(&self, x: f32, y: f32) -> bool {
        self.menu.hit(x, y, self.pill_slack())
    }

    pub fn on_fast(&self, x: f32, y: f32) -> bool {
        self.fast.hit(x, y, self.pill_slack())
    }

    /// Extra reach of the top buttons: up to half the gap to L and R.
    fn pill_slack(&self) -> f32 {
        (self.l.y - self.fast.y - self.fast.h as i32) as f32 / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: [(usize, usize); 2] = [(2400, 1080), (1080, 2400)];
    const GB: (usize, usize) = (160, 144);
    const GBA: (usize, usize) = (240, 160);

    /// The layouts of both consoles on these screens.
    fn layouts(screens: impl IntoIterator<Item = (usize, usize)>) -> impl Iterator<Item = (String, Layout)> {
        let one = |(w, h), size, top| (format!("{w}x{h}, {size:?}, {top}"), Layout::new(canvas_size(w, h), size, top));
        let all = move |screen| [(GB, 0), (GBA, 0), (GB, 60), (GBA, 60)].map(|(size, top)| one(screen, size, top));
        screens.into_iter().flat_map(all)
    }

    #[test]
    fn the_canvas_is_the_screen_divided_evenly() {
        assert_eq!(canvas_size(2400, 1080), (1200, 540));
        assert_eq!(canvas_size(1080, 2400), (540, 1200));
        assert_eq!(canvas_size(1280, 800), (1280, 800));
        // Tiny or odd windows still hold one picture.
        assert_eq!(canvas_size(100, 100), GBA);
    }

    #[test]
    fn the_picture_and_controls_fit_and_do_not_overlap() {
        for (at, l) in layouts(PHONE.into_iter().chain([(1280, 800), (800, 1280), (2560, 1600)])) {
            let ((cw, ch), (w, h)) = (l.canvas, l.size);
            let (gx, gy) = l.game;
            assert!(gx >= 0 && gy >= 0, "{at}");
            assert!(gx as usize + w * l.scale <= cw && gy as usize + h * l.scale <= ch, "{at}");
            for c in [l.dpad, l.a, l.b] {
                assert!(c.x - c.r >= 0.0 && c.x + c.r <= cw as f32, "{at} {c:?}");
                assert!(c.y - c.r >= 0.0 && c.y + c.r <= ch as f32, "{at} {c:?}");
            }
            for p in [l.select, l.start, l.menu, l.fast, l.l, l.r] {
                assert!(p.x >= 0 && p.x as usize + p.w <= cw, "{at} {p:?}");
                assert!(p.y >= 0 && p.y as usize + p.h <= ch, "{at} {p:?}");
            }
            // No control lies on another.
            let pill = |p: Pill| (p.x as f32, p.y as f32, (p.x + p.w as i32) as f32, (p.y + p.h as i32) as f32);
            let pills = [l.select, l.start, l.menu, l.fast, l.l, l.r].map(pill);
            let discs = [l.dpad, l.a, l.b];
            for (i, p) in pills.iter().enumerate() {
                for q in &pills[i + 1..] {
                    assert!(p.2 <= q.0 || q.2 <= p.0 || p.3 <= q.1 || q.3 <= p.1, "{at}: {p:?} on {q:?}");
                }
                for c in discs {
                    let near = (c.x - c.x.clamp(p.0, p.2)).hypot(c.y - c.y.clamp(p.1, p.3));
                    assert!(near >= c.r, "{at}: {p:?} on {c:?}");
                }
            }
            for (i, c) in discs.iter().enumerate() {
                for d in &discs[i + 1..] {
                    assert!((c.x - d.x).hypot(c.y - d.y) >= c.r + d.r, "{at}: {c:?} on {d:?}");
                }
            }
        }
    }

    #[test]
    fn in_portrait_the_picture_stays_below_the_status_bar() {
        for size in [GB, GBA] {
            let (without, with) = (Layout::new((540, 1200), size, 0), Layout::new((540, 1200), size, 60));
            assert_eq!((without.game.1, with.game.1), (0, 60 + GAP as i32));
            assert_eq!(with.scale, without.scale, "as large as before");
            // On its side there is no bar over the picture.
            assert_eq!(Layout::new((1200, 540), size, 60), Layout::new((1200, 540), size, 0));
        }
        // Nonsense from the system does not push it off the screen.
        assert!(Layout::new((540, 1200), GBA, 5000).game.1 <= 150);
    }

    #[test]
    fn on_wide_phones_no_control_covers_the_picture() {
        for (at, l) in layouts([(2400, 1080), (1920, 1080), (2340, 1080), (2960, 1440), (1600, 720)]) {
            let (left, right) = (l.game.0 as f32, (l.game.0 as usize + l.size.0 * l.scale) as f32);
            let clear = |x0: f32, x1: f32| x1 <= left || x0 >= right;
            for c in [l.dpad, l.a, l.b] {
                assert!(clear(c.x - c.r, c.x + c.r), "{at} {c:?}");
            }
            for p in [l.select, l.start, l.menu, l.fast, l.l, l.r] {
                assert!(clear(p.x as f32, (p.x + p.w as i32) as f32), "{at} {p:?}");
            }
        }
    }

    #[test]
    fn touches_press_the_right_buttons() {
        for (_, l) in layouts(PHONE) {
            let d = l.dpad;
            assert_eq!(l.buttons_at(d.x, d.y), 0, "dead centre");
            assert_eq!(l.buttons_at(d.x + d.r * 0.8, d.y), key::RIGHT);
            assert_eq!(l.buttons_at(d.x, d.y - d.r * 0.8), key::UP);
            assert_eq!(l.buttons_at(d.x - d.r * 0.6, d.y + d.r * 0.6), key::LEFT | key::DOWN);
            assert_eq!(l.buttons_at(l.a.x, l.a.y), key::A);
            assert_eq!(l.buttons_at(l.b.x, l.b.y), key::B);
            for (p, bit) in [(l.l, key::L), (l.r, key::R)] {
                let (x, y) = ((p.x + p.w as i32 / 2) as f32, (p.y + p.h as i32 / 2) as f32);
                assert_eq!(l.buttons_at(x, y), if l.shoulders { bit } else { 0 });
                assert!(!l.on_menu(x, y) && !l.on_fast(x, y));
            }
            let (mx, my) = ((l.a.x + l.b.x) / 2.0, (l.a.y + l.b.y) / 2.0);
            assert_eq!(l.buttons_at(mx, my), key::A | key::B, "between A and B");
            let s = l.start;
            assert_eq!(l.buttons_at((s.x + 4) as f32, (s.y + 4) as f32), key::START);
            assert!(l.on_menu((l.menu.x + 2) as f32, (l.menu.y + 2) as f32));
            // The middle of the picture presses nothing.
            let (gx, gy) = l.game;
            let mid = (gx as f32 + (l.size.0 * l.scale) as f32 / 2.0, gy as f32 + (l.size.1 * l.scale) as f32 / 2.0);
            assert_eq!(l.buttons_at(mid.0, mid.1), 0);
        }
    }
}

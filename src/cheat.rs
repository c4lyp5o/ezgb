//! Cheat codes: Game Boy GameShark (`01FF16D0`, RAM) and Game Boy Game Genie
//! (`0A1-B9F`, ROM). [`Cheats`] is one game's list, kept as a text file
//! `<rom>.ezgb-cheats`, one per line:
//!
//! ```text
//! [x] 01FF16D0 Infinite lives
//! [ ] 0A1-B9F Start with 10 lives
//! ```
//!
//! GameShark: eight hex digits `ttvvaaaa`. `tt` is the type (only `01`, an
//! 8-bit RAM write, is supported), `vv` is the byte to write and `aaaa` is the
//! address with its halves swapped (low byte first, so `16D0` is address
//! `D016`). It is written before every frame, so the game cannot change it
//! for long.
//!
//! Game Genie: nine hex digits `DDD-DDD-DDD` (the first six also work, and the
//! hyphens are optional). Decode from Jeff Frohwein's notes and the gbgenie
//! reference:
//!
//! - `DD` (digits 0-1) is the replace value.
//! - address digits 2, 4, 5 are nibbles 8-11, 4-7 and 0-3; digit 6 is the
//!   complement of nibble 12-15 (`0xF - digit6`). The top nibble must be 0-7
//!   (ROM).
//! - digits 6, 8 (of the remaining three) hold the compare value: XOR `$FF`,
//!   rotate right by 2, XOR `$45`. Digit 7 is a check nibble, ignored.
//!
//! A Game Genie code replaces what the CPU reads from a ROM address, when the
//! byte the cartridge would return matches the compare value (if there is
//! one). It does not change the cartridge's ROM, and it is not part of a save
//! state.

use std::fmt;

/// One cheat: where it writes / patches and the byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// Write `value` to RAM `addr` before every frame.
    Ram { addr: u16, value: u8 },
    /// When ROM `addr` is read and the cartridge returns `compare` (if set),
    /// return `value` instead.
    Rom { addr: u16, value: u8, compare: Option<u8> },
}

impl Code {
    /// The address this code touches.
    pub fn addr(self) -> u16 {
        match self {
            Code::Ram { addr, .. } | Code::Rom { addr, .. } => addr,
        }
    }

    /// The byte it writes / substitutes.
    pub fn value(self) -> u8 {
        match self {
            Code::Ram { value, .. } | Code::Rom { value, .. } => value,
        }
    }

    /// The compare value, for ROM codes that have one.
    pub fn compare(self) -> Option<u8> {
        match self {
            Code::Ram { .. } => None,
            Code::Rom { compare, .. } => compare,
        }
    }
}

/// What a line of the cheat file is: either a real cheat or a remark/typo
/// that stays in the file as-is.
#[derive(Clone, Debug, PartialEq)]
struct Cheat {
    on: bool,
    code: String,
    name: String,
    codes: Vec<Code>,
}

impl Cheat {
    fn read(line: &str) -> Cheat {
        let line = line.trim();
        let (on, text) = match line.strip_prefix("[ ]") {
            Some(text) => (false, text),
            None => (true, line.strip_prefix("[x]").unwrap_or(line)),
        };
        let (code, name) = text.trim().split_once(char::is_whitespace).unwrap_or((text.trim(), ""));
        match read_codes(code) {
            Some((code, codes)) => Cheat { on, code, name: name.trim().into(), codes },
            None => Cheat { on: false, code: String::new(), name: line.into(), codes: Vec::new() },
        }
    }

    fn line(&self) -> String {
        if self.codes.is_empty() {
            return self.name.clone();
        }
        format!("[{}] {} {}", if self.on { 'x' } else { ' ' }, self.code, self.name).trim_end().into()
    }

    fn label(&self) -> String {
        match (self.codes.is_empty(), self.name.is_empty()) {
            (false, true) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.code),
            (false, false) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.name),
            (true, _) => format!("    {}", self.name),
        }
    }
}

/// What a text that is no code gets told.
pub const NOT_A_CODE: &str = "Not a code. They look like 01FF16D0 or 0A1-B9F";

/// What choosing an item of the cheat menu did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The list changed: write it, and give the machine its codes.
    Changed,
    /// Ask for a new code.
    Add,
    Nothing,
}

/// The cheats of one game, and the menu that shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cheats {
    list: Vec<Cheat>,
    /// The menu asks which one to remove.
    removing: bool,
}

impl Cheats {
    /// Read a cheat file: one per line, `[x] 01FF16D0 Infinite lives`, with
    /// `[ ]` for one that is off.
    pub fn from_text(text: &str) -> Cheats {
        let list = text.lines().filter(|l| !l.trim().is_empty()).map(Cheat::read).collect();
        Cheats { list, removing: false }
    }

    pub fn to_text(&self) -> String {
        self.list.iter().map(|c| c.line() + "\n").collect()
    }

    /// The codes that are on.
    pub fn codes(&self) -> Vec<Code> {
        self.list.iter().filter(|c| c.on).flat_map(|c| c.codes.iter().copied()).collect()
    }

    /// Add one, switched on.
    pub fn add(&mut self, code: &str, name: &str) -> Result<(), String> {
        let (code, codes) = read_codes(code).ok_or(NOT_A_CODE)?;
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.list.push(Cheat { on: true, code, name, codes });
        Ok(())
    }

    /// Open the menu: its cheats, then what can be done.
    pub fn open(&mut self) {
        self.removing = false;
    }

    pub fn title(&self) -> &'static str {
        if self.removing { "Remove which?" } else { "Cheats" }
    }

    pub fn items(&self) -> Vec<String> {
        let mut items: Vec<String> = self.list.iter().map(Cheat::label).collect();
        if !self.removing {
            items.push("Add a code...".into());
            if !self.list.is_empty() {
                items.push("Remove a code...".into());
            }
        }
        items
    }

    /// Item `i` of [`Cheats::items`] was chosen.
    pub fn choose(&mut self, i: usize) -> Choice {
        let n = self.list.len();
        if self.removing {
            self.removing = false;
            if i < n {
                self.list.remove(i);
                return Choice::Changed;
            }
        } else if let Some(c) = self.list.get_mut(i) {
            if !c.codes.is_empty() {
                c.on = !c.on;
                return Choice::Changed;
            }
        } else if i == n {
            return Choice::Add;
        } else {
            self.removing = true;
        }
        Choice::Nothing
    }

    /// Back: true when it only left the question which one to remove.
    pub fn back(&mut self) -> bool {
        std::mem::take(&mut self.removing)
    }
}

/// Read one or more codes, GameShark or Game Genie, `+`, `,` or spaces
/// between them. Returns them as one word (the text the file keeps), and what
/// they do. A Game Genie code must have its hyphens (`DDD-DDD`, or
/// `DDD-DDD-DDD` with a compare byte).
fn read_codes(text: &str) -> Option<(String, Vec<Code>)> {
    let packed: String = text.chars().filter(|c| !c.is_whitespace() && !"+,:".contains(*c)).collect();
    let packed = packed.to_ascii_uppercase();
    let (mut words, mut codes, mut rest) = (Vec::new(), Vec::new(), packed.as_str());
    while !rest.is_empty() {
        let b = rest.as_bytes();
        let (word, after) = if b.get(3) == Some(&b'-') {
            let n = if b.get(7) == Some(&b'-') { 11 } else { 7 };
            rest.split_at_checked(n)?
        } else {
            rest.split_at_checked(8)?
        };
        let digits = word.replace('-', "");
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        codes.push(decode(&digits)?);
        words.push(word);
        rest = after;
    }
    (!codes.is_empty()).then(|| (words.join("+"), codes))
}

/// Decode one code with its hyphens stripped: 8 digits of GameShark, or 6 / 9
/// digits of Game Genie.
fn decode(digits: &str) -> Option<Code> {
    let nibble = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    match digits.len() {
        8 => {
            let n = u32::from_str_radix(digits, 16).ok()?;
            let typ = (n >> 24) as u8;
            let value = (n >> 16) as u8;
            let lo = (n >> 8) as u8;
            let hi = n as u8;
            if typ != 0x01 {
                return None;
            }
            let addr = u16::from_le_bytes([lo, hi]);
            Some(Code::Ram { addr, value })
        }
        6 | 9 => {
            let d: Vec<u8> = digits.bytes().map(nibble).collect::<Option<_>>()?;
            let value = d[0] << 4 | d[1];
            // Digit 5 is the complement of address bits 12-15; it must leave
            // the address in ROM (0x0000-0x7FFF).
            let hi = 0x0f - d[5];
            if hi > 7 {
                return None;
            }
            let addr = (hi as u16) << 12 | (d[2] as u16) << 8 | (d[3] as u16) << 4 | d[4] as u16;
            let compare = if digits.len() == 9 {
                let raw = ((d[6] << 4) | d[8]) ^ 0xff;
                Some(raw.rotate_right(2) ^ 0x45)
            } else {
                None
            };
            Some(Code::Rom { addr, value, compare })
        }
        _ => None,
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Code::Ram { addr, value } => {
                write!(f, "01{value:02X}{:02X}{:02X}", *addr as u8, (*addr >> 8) as u8)
            }
            Code::Rom { addr, value, compare } => {
                let d2 = (addr >> 8) & 0xF;
                let d3 = (addr >> 4) & 0xF;
                let d4 = addr & 0xF;
                let d5 = 0xF - ((addr >> 12) & 0xF);
                write!(f, "{value:02X}{d2:X}-{d3:X}{d4:X}{d5:X}")?;
                if let Some(c) = compare {
                    let num = (c ^ 0x45).rotate_left(2) ^ 0xff;
                    let d6 = num >> 4;
                    let d7 = d6 ^ 0x08;
                    let d8 = num & 0xF;
                    write!(f, "-{d6:X}{d7:X}{d8:X}")
                } else {
                    Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(text: &str) -> Option<Vec<(u16, u8)>> {
        read_codes(text).map(|(_, c)| c.iter().map(|c| (c.addr(), c.value())).collect())
    }

    #[test]
    fn gameshark_ram_write_is_low_byte_first() {
        // 01FF16D0: type 01, value FF, address D016 (low byte first: 16 D0).
        assert_eq!(codes("01FF16D0"), Some(vec![(0xD016, 0xFF)]));
        assert_eq!(codes("010238CD"), Some(vec![(0xCD38, 0x02)]));
    }

    /// The published examples in Frohwein's Game Genie notes.
    #[test]
    fn game_genie_examples_decode_as_published() {
        // 0A1-B9F: Addams Family, address 01B9 gets 0A, no compare.
        assert_eq!(read_codes("0A1-B9F").unwrap().1, vec![Code::Rom { addr: 0x01B9, value: 0x0A, compare: None }]);
        // 068-5FF-E66: Adventure Island, 085F: 03 -> 06.
        assert_eq!(
            read_codes("068-5FF-E66").unwrap().1,
            vec![Code::Rom { addr: 0x085F, value: 0x06, compare: Some(0x03) }]
        );
        // 05D-49C-E62: Super Mario Land, 3D49: 02 -> 05.
        assert_eq!(
            read_codes("05D-49C-E62").unwrap().1,
            vec![Code::Rom { addr: 0x3D49, value: 0x05, compare: Some(0x02) }]
        );
    }

    #[test]
    fn codes_round_trip_through_display() {
        for text in ["0A1-B9F", "068-5FF-E66", "05D-49C-E62", "001-5CA-E62", "01FF16D0"] {
            let c = read_codes(text).unwrap().1[0];
            assert_eq!(c.to_string(), text.to_ascii_uppercase(), "{text}");
        }
    }

    /// Cross-check against the gbgenie reference decode (digit positions are
    /// the whole format).
    #[test]
    fn game_genie_matches_the_reference_decode() {
        let c = read_codes("001-5CA-E62").unwrap().1[0];
        assert_eq!(c, Code::Rom { addr: 0x515C, value: 0x00, compare: Some(0x02) });
    }

    #[test]
    fn several_codes_and_hyphens_are_read() {
        assert_eq!(codes("01FF16D0+0A1-B9F"), Some(vec![(0xD016, 0xFF), (0x01B9, 0x0A)]));
        assert_eq!(codes("01ff16d0 0a1-b9f"), Some(vec![(0xD016, 0xFF), (0x01B9, 0x0A)]));
    }

    #[test]
    fn bad_codes_are_rejected() {
        for bad in ["", "01FF16D", "01FF16D00", "01FF16XX", "0A1-B9", "ZZZZZZZZ", "020238CD"] {
            assert_eq!(codes(bad), None, "{bad}");
        }
        // Game Genie addresses must be in ROM (0x0000-0x7FFF): top nibble 8+
        // means digit 6 is below 8.
        assert_eq!(read_codes("0A1-B9F"), Some(("0A1-B9F".into(), vec![Code::Rom { addr: 0x01B9, value: 0x0A, compare: None }])));
        assert_eq!(codes("0A1-B90"), None);
    }

    #[test]
    fn a_file_keeps_every_line() {
        let text = "# from a magazine\n[x] 01FF16D0 Infinite lives\n[ ] 0A1-B9F\n0102 12 typo\n";
        let list = Cheats::from_text(text);
        assert_eq!(list.to_text(), text);
        assert_eq!(list.codes(), [Code::Ram { addr: 0xD016, value: 0xFF }]);
        assert_eq!(Cheats::from_text("\n01ff16d0\tLives\r\n").to_text(), "[x] 01FF16D0 Lives\n");
    }

    #[test]
    fn the_menu_switches_adds_and_removes() {
        let mut c = Cheats::default();
        assert_eq!(c.items(), ["Add a code..."]);
        assert_eq!(c.choose(0), Choice::Add);
        assert!(c.add("01FF16D", "").is_err());
        c.add("01FF16D0", " Always\n99 ").unwrap();
        c.add("0A1-B9F", "").unwrap();
        assert_eq!(c.items(), ["[x] Always 99", "[x] 0A1-B9F", "Add a code...", "Remove a code..."]);
        assert_eq!(c.choose(0), Choice::Changed);
        assert_eq!(c.codes(), [Code::Rom { addr: 0x01B9, value: 0x0A, compare: None }]);
        assert_eq!(c.choose(3), Choice::Nothing);
        assert_eq!((c.title(), c.items().len()), ("Remove which?", 2));
        assert!(c.back() && !c.back());
        c.choose(3);
        assert_eq!(c.choose(1), Choice::Changed);
        assert_eq!(c.to_text(), "[ ] 01FF16D0 Always 99\n");
    }
}

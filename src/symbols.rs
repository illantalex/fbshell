//! The table of special characters over the bottom of the terminal, opened with the Sym soft
//! key: a tap types a character, or the arrow keys / jog dial and Enter do.

use crate::canvas::Canvas;
use crate::touch::Touch;
use embedded_graphics::mono_font::iso_8859_1::FONT_10X20;

const COLS: usize = 8;
const ROWS: usize = 4;
/// All of ASCII's; the ones that phone keys lack come first
const TABLE: &[u8; COLS * ROWS] = b"|~_\\`^&%$=\"<>[]{}#*@/();:'.,!?+-";
const CELL_H: i32 = 28;
const PANEL_H: i32 = ROWS as i32 * CELL_H + 2;

const BG: u32 = 0x1c2330;
const KEY_BG: u32 = 0x2b3444;
const SEL_BG: u32 = 0x2f6fbf;
const PRESSED_BG: u32 = 0x5a96e0;
const FG: u32 = 0xe8e8e8;

#[derive(Debug, PartialEq)]
pub enum Pick {
    /// still choosing
    Open,
    /// closed without a choice
    Close,
    Char(u8),
    /// not for the table: close it and handle the input as usual
    Pass,
}

pub struct Symbols {
    /// the edge below the table
    bottom: i32,
    w: i32,
    pub open: bool,
    sel: usize,
    pressed: bool,
}

impl Symbols {
    pub fn new(screen_w: usize, bottom: i32) -> Symbols {
        Symbols { bottom, w: screen_w as i32, open: false, sel: 0, pressed: false }
    }

    /// Open or close; the character chosen last stays selected.
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.pressed = false;
    }

    fn at(&self, x: i32, y: i32) -> Option<usize> {
        let (y0, x) = (self.bottom - PANEL_H + 1, x.clamp(0, self.w - 1));
        let row = (y - y0).div_euclid(CELL_H);
        (0..ROWS as i32).contains(&row).then(|| row as usize * COLS + (x * COLS as i32 / self.w) as usize)
    }

    /// Touch: the character under the finger is typed when it is lifted; a tap beside the
    /// table closes it.
    pub fn touch(&mut self, t: Touch) -> Pick {
        let (x, y) = match t {
            Touch::Down(x, y) | Touch::Move(x, y) | Touch::Up(x, y) => (x, y),
        };
        let at = self.at(x, y);
        if let Touch::Up(..) = t {
            let was_on = std::mem::take(&mut self.pressed);
            return match at {
                Some(i) => Pick::Char(TABLE[i]),
                None if was_on => Pick::Open,
                None => Pick::Close,
            };
        }
        if let Some(i) = at {
            self.sel = i;
        }
        self.pressed = at.is_some();
        Pick::Open
    }

    /// Keys: arrows move, Enter types, Back (Ctrl-C), Backspace and Esc close.
    pub fn input(&mut self, input: &[u8]) -> Pick {
        let n = TABLE.len();
        let mut rest = input;
        while !rest.is_empty() {
            let len = match rest {
                [0x1b, b'[' | b'O', c @ b'A'..=b'D', ..] => {
                    self.sel = match c {
                        b'A' => (self.sel + n - COLS) % n,
                        b'B' => (self.sel + COLS) % n,
                        b'C' => (self.sel + 1) % n,
                        _ => (self.sel + n - 1) % n,
                    };
                    3
                }
                [b'\r' | b'\n', ..] => return Pick::Char(TABLE[self.sel]),
                [0x1b] | [0x03 | 0x7f, ..] => return Pick::Close,
                _ => return Pick::Pass,
            };
            rest = &rest[len..];
        }
        Pick::Open
    }

    pub fn draw(&self, c: &mut Canvas) {
        let top = self.bottom - PANEL_H;
        c.fill(0, top, self.w, PANEL_H, BG);
        for (i, &ch) in TABLE.iter().enumerate() {
            let (col, row) = ((i % COLS) as i32, (i / COLS) as i32);
            let x0 = col * self.w / COLS as i32;
            let x1 = (col + 1) * self.w / COLS as i32;
            let (x, y, w, h) = (x0 + 1, top + 2 + row * CELL_H, x1 - x0 - 2, CELL_H - 2);
            let bg = match (i == self.sel, self.pressed) {
                (true, true) => PRESSED_BG,
                (true, false) => SEL_BG,
                _ => KEY_BG,
            };
            c.fill(x, y, w, h, bg);
            let s = (ch as char).to_string();
            c.text(x + (w - 10) / 2, y + (h - 20) / 2, &s, &FONT_10X20, FG, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_every_ascii_symbol_once() {
        let mut t = TABLE.to_vec();
        t.sort();
        let all: Vec<u8> = (0x21..0x7f).filter(|b: &u8| b.is_ascii_punctuation()).collect();
        assert_eq!(t, all);
    }

    #[test]
    fn keys_choose() {
        let mut s = Symbols::new(240, 300);
        assert_eq!(s.input(b"\x1b[C\x1b[B"), Pick::Open);
        assert_eq!(s.input(b"\r"), Pick::Char(TABLE[9]));
        assert_eq!(s.input(b"\x1b[A\x1b[D\x1b[D\r"), Pick::Char(TABLE[31]));
        assert_eq!(s.input(b"\x03"), Pick::Close);
        assert_eq!(s.input(b"a"), Pick::Pass);
    }

    #[test]
    fn taps_choose() {
        let mut s = Symbols::new(240, 300);
        let top = 300 - PANEL_H;
        assert_eq!(s.touch(Touch::Down(45, top + 5)), Pick::Open);
        assert_eq!(s.touch(Touch::Up(45, top + 5)), Pick::Char(TABLE[1]));
        assert_eq!(s.touch(Touch::Up(239, 298)), Pick::Char(TABLE[31]));
        // slid off the table: nothing typed, still open; a tap beside it closes
        s.touch(Touch::Down(45, top + 5));
        assert_eq!(s.touch(Touch::Up(45, top - 9)), Pick::Open);
        s.touch(Touch::Down(45, top - 9));
        assert_eq!(s.touch(Touch::Up(45, top - 9)), Pick::Close);
    }
}

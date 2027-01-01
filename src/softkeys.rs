//! The row of on-screen keys under the terminal: what a phone keypad lacks (Esc, Tab, Ctrl,
//! arrows), Sym for the table of special characters, the language if there are several, and Home, back to the launcher with the program left running.

use crate::canvas::Canvas;
use embedded_graphics::mono_font::iso_8859_1::FONT_6X12;

pub const KEYS_H: usize = 20;

const BG: u32 = 0x1c2330;
const KEY_BG: u32 = 0x2b3444;
const PRESSED_BG: u32 = 0x5a96e0;
const LATCHED_BG: u32 = 0x2f6fbf;
const FG: u32 = 0xe8e8e8;

#[derive(Clone, Copy, PartialEq)]
pub enum SoftKey {
    Esc,
    Tab,
    Ctrl,
    Sym,
    /// The language: what it is now
    Language(&'static str),
    Left,
    Up,
    Down,
    Right,
    Home,
}

const KEYS: [SoftKey; 9] = [
    SoftKey::Esc,
    SoftKey::Tab,
    SoftKey::Ctrl,
    SoftKey::Sym,
    SoftKey::Left,
    SoftKey::Up,
    SoftKey::Down,
    SoftKey::Right,
    SoftKey::Home,
];

pub struct SoftKeys {
    y0: i32,
    w: i32,
    pub pressed: Option<SoftKey>,
    /// Ctrl applies to the next key typed
    pub ctrl: bool,
    /// the table of special characters is open
    pub sym: bool,
    /// the label of the language button, if there is one
    pub language: Option<&'static str>,
}

impl SoftKeys {
    pub fn new(screen_w: usize, screen_h: usize) -> SoftKeys {
        SoftKeys { y0: (screen_h - KEYS_H) as i32, w: screen_w as i32, pressed: None, ctrl: false, sym: false, language: None }
    }

    pub fn top(&self) -> i32 {
        self.y0
    }

    fn keys(&self) -> Vec<SoftKey> {
        let mut v = KEYS.to_vec();
        if let Some(l) = self.language {
            v.insert(4, SoftKey::Language(l));
        }
        v
    }

    pub fn key_at(&self, x: i32, y: i32) -> Option<SoftKey> {
        if y < self.y0 {
            return None;
        }
        let keys = self.keys();
        let i = (x * keys.len() as i32 / self.w).clamp(0, keys.len() as i32 - 1);
        Some(keys[i as usize])
    }

    /// Bytes for a key; `app_cursor`: the program asked for application cursor keys.
    pub fn bytes(key: SoftKey, app_cursor: bool) -> &'static [u8] {
        let arrow = |normal: &'static [u8], app: &'static [u8]| if app_cursor { app } else { normal };
        match key {
            SoftKey::Esc => b"\x1b",
            SoftKey::Tab => b"\t",
            SoftKey::Left => arrow(b"\x1b[D", b"\x1bOD"),
            SoftKey::Up => arrow(b"\x1b[A", b"\x1bOA"),
            SoftKey::Down => arrow(b"\x1b[B", b"\x1bOB"),
            SoftKey::Right => arrow(b"\x1b[C", b"\x1bOC"),
            SoftKey::Ctrl | SoftKey::Sym | SoftKey::Language(_) | SoftKey::Home => b"",
        }
    }

    pub fn draw(&self, c: &mut Canvas) {
        let font = &FONT_6X12;
        c.fill(0, self.y0, self.w, KEYS_H as i32, BG);
        let keys = self.keys();
        let n = keys.len() as i32;
        for (i, &k) in keys.iter().enumerate() {
            let x0 = i as i32 * self.w / n;
            let x1 = (i as i32 + 1) * self.w / n;
            let bg = if self.pressed == Some(k) {
                PRESSED_BG
            } else if (k == SoftKey::Ctrl && self.ctrl) || (k == SoftKey::Sym && self.sym) {
                LATCHED_BG
            } else {
                KEY_BG
            };
            let (x, y, w, h) = (x0 + 1, self.y0 + 2, x1 - x0 - 2, KEYS_H as i32 - 3);
            c.fill(x, y, w, h, bg);
            let (cx, cy) = (x + w / 2, y + h / 2);
            let label = match k {
                SoftKey::Esc => "Esc",
                SoftKey::Tab => "Tab",
                SoftKey::Ctrl => "Ctl",
                SoftKey::Sym => "Sym",
                SoftKey::Language(l) => l,
                SoftKey::Home if w >= 24 => "Home",
                _ => "",
            };
            if !label.is_empty() {
                c.text(cx - 3 * label.len() as i32, cy - 6, label, font, FG, None);
                continue;
            }
            if k == SoftKey::Home {
                // a house: too narrow for the word
                for d in 0..5 {
                    c.fill(cx - d, cy - 5 + d, 2 * d + 1, 1, FG);
                }
                c.fill(cx - 3, cy, 7, 4, FG);
                c.fill(cx, cy + 1, 1, 3, bg);
                continue;
            }
            // arrows: a triangle 7 px across
            for d in 0..4 {
                let len = 7 - 2 * d;
                match k {
                    // d = 0 is the wide end
                    SoftKey::Up => c.fill(cx - len / 2, cy + 1 - d, len, 1, FG),
                    SoftKey::Down => c.fill(cx - len / 2, cy - 2 + d, len, 1, FG),
                    SoftKey::Left => c.fill(cx + 1 - d, cy - len / 2, 1, len, FG),
                    SoftKey::Right => c.fill(cx - 2 + d, cy - len / 2, 1, len, FG),
                    _ => {}
                }
            }
        }
    }
}

/// Apply a latched Ctrl to the first byte of typed input (letters and @[\]^_ become control
/// characters).
pub fn ctrl(input: &[u8]) -> Vec<u8> {
    let mut v = input.to_vec();
    if let Some(b) = v.first_mut() {
        if b.is_ascii_alphabetic() || (b'@'..=b'_').contains(b) {
            *b = b.to_ascii_uppercase() & 0x1f;
        } else if *b == b' ' {
            *b = 0;
        }
    }
    v
}

/// Arrow keys in the plain form (as a keypad daemon types them) to the application form,
/// for programs that switched to application cursor keys.
pub fn app_cursor_keys(input: &[u8]) -> Vec<u8> {
    let mut v = input.to_vec();
    let mut i = 0;
    while i + 2 < v.len() {
        if v[i] == 0x1b && v[i + 1] == b'[' && (b'A'..=b'D').contains(&v[i + 2]) {
            v[i + 1] = b'O';
            i += 3;
        } else {
            i += 1;
        }
    }
    v
}

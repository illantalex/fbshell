//! Languages for a keypad that types Latin letters: each letter key types another letter, held
//! down the next one it has. The button next to Sym or Shift + Space changes the language.
//!
//! /etc/fbshell/keyboard.conf: `languages = en uk de`, the first one is there at the start.
//! Without it there is only English, and no button.
//!
//! The keypad's daemon types `HELD` when a letter is held, in place of repeating it, while
//! `KEYS` says so; and `NEXT`, `LOUDER` and `QUIETER` only while that file is there, as
//! these would be nonsense on a bare console.

use crate::canvas::Canvas;
use embedded_graphics::mono_font::iso_8859_1::{FONT_10X20, FONT_6X12};
use std::fs;

const CONF: &str = "/etc/fbshell/keyboard.conf";
/// The language now, and "hold" if held keys have more letters
const KEYS: &str = "/run/fbshell-keys";

/// Shift + Space
pub const NEXT: &[u8] = b"\x1b[32;2u";
/// Shift F1, sent while a letter is held
pub const HELD: &[u8] = b"\x1b[25~";

pub struct Layout {
    code: &'static str,
    pub label: &'static str,
    /// the key's Latin letter (or comma), then the letters it types: the first at once
    keys: &'static [&'static str],
}

const LAYOUTS: [Layout; 4] = [
    Layout { code: "en", label: "EN", keys: &[] },
    Layout { code: "de", label: "DE", keys: &["aaä", "ooö", "uuü", "ssß", "eeé"] },
    Layout {
        code: "uk",
        label: "UA",
        keys: &[
            "qй", "wц", "eу", "rк", "tе", "zн", "uгґ", "iш", "oщ", "pзхї", "aф", "sі", "dв", "fа", "gп", "hр", "jо", "kл",
            "lджє", ",б,", "yя", "xч", "cс", "vм", "bи", "nт", "mью",
        ],
    },
    Layout {
        code: "ru",
        label: "RU",
        keys: &[
            "qй", "wц", "eу", "rк", "tеё", "zн", "uг", "iш", "oщ", "pзхъ", "aф", "sы", "dв", "fа", "gп", "hр", "jо", "kл",
            "lджэ", ",б,", "yя", "xч", "cс", "vм", "bи", "nт", "mью",
        ],
    },
];

/// The keypad's rows
const ROWS: [&str; 3] = ["qwertzuiop", "asdfghjkl", ",yxcvbnm."];

impl Layout {
    fn key(&self, c: char) -> Option<Vec<char>> {
        self.keys.iter().find(|k| k.starts_with(c)).map(|k| k.chars().skip(1).collect())
    }
}

pub struct Keyboard {
    layouts: Vec<&'static Layout>,
    cur: usize,
    /// the letters of the key typed last, and which of them it is now
    last: Option<(Vec<char>, usize)>,
    /// show what the keys type, until the next one
    pub help: bool,
}

fn upper(c: char) -> char {
    // not for ß, which would become two
    let mut u = c.to_uppercase();
    if u.len() == 1 { u.next().unwrap() } else { c }
}

fn push(out: &mut Vec<u8>, c: char) {
    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

fn languages(conf: &str) -> Vec<&'static Layout> {
    let names = conf.lines().filter_map(|l| l.split('#').next()?.split_once('=')).filter(|(n, _)| n.trim() == "languages").last();
    let names = names.map_or("", |(_, v)| v);
    let mut v: Vec<&'static Layout> = Vec::new();
    for l in names.split_whitespace().filter_map(|n| LAYOUTS.iter().find(|l| l.code == n)) {
        if !v.iter().any(|o| o.code == l.code) {
            v.push(l);
        }
    }
    if v.is_empty() {
        v.push(&LAYOUTS[0]);
    }
    v
}

impl Keyboard {
    pub fn load() -> Keyboard {
        let k = Keyboard::new(&fs::read_to_string(CONF).unwrap_or_default());
        k.tell();
        k
    }

    fn new(conf: &str) -> Keyboard {
        Keyboard { layouts: languages(conf), cur: 0, last: None, help: false }
    }

    fn layout(&self) -> &'static Layout {
        self.layouts[self.cur]
    }

    /// For the button; None if there is only one language
    pub fn label(&self) -> Option<&'static str> {
        (self.layouts.len() > 1).then(|| self.layout().label)
    }

    fn tell(&self) {
        let l = self.layout();
        let _ = fs::write(KEYS, format!("{}{}\n", l.code, if l.keys.is_empty() { "" } else { " hold" }));
    }

    pub fn switch(&mut self) {
        self.cur = (self.cur + 1) % self.layouts.len();
        self.last = None;
        self.help = !self.layout().keys.is_empty();
        self.tell();
    }

    /// Typed input in the language chosen
    pub fn typed(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len() * 2);
        let mut rest = input;
        // a keypad's multi-tap (Backspace and the next symbol at once) types symbols, not letters
        let mut replaced = false;
        while let Some(&b) = rest.first() {
            if rest.starts_with(HELD) {
                rest = &rest[HELD.len()..];
                if let Some((letters, i)) = self.last.as_mut().filter(|(l, _)| l.len() > 1) {
                    *i = (*i + 1) % letters.len();
                    out.push(0x7f);
                    push(&mut out, letters[*i]);
                }
                continue;
            }
            let len = match rest {
                // an escape sequence to its final byte
                [0x1b, b'[', r @ ..] => 2 + r.iter().position(|b| (0x40..0x7f).contains(b)).map_or(r.len(), |i| i + 1),
                [0x1b, b'O', _, ..] => 3,
                _ => 1,
            };
            let latin = b.to_ascii_lowercase() as char;
            // Shift and the comma's key type a semicolon
            let key = if b == b';' { ',' } else { latin };
            let letters = if len > 1 || replaced { None } else { self.layout().key(key) };
            match letters {
                Some(mut l) => {
                    if b.is_ascii_uppercase() || b == b';' {
                        l = l.into_iter().map(upper).collect();
                    }
                    push(&mut out, l[0]);
                    self.last = Some((l, 0));
                }
                None => {
                    out.extend_from_slice(&rest[..len]);
                    self.last = None;
                }
            }
            replaced = b == 0x7f;
            rest = &rest[len..];
        }
        out
    }

    /// What the keys type, over the bottom of the terminal down to `bottom`
    pub fn draw(&self, c: &mut Canvas, bottom: i32) {
        const H: i32 = 28;
        let w = c.w as i32;
        let top = bottom - 3 * H - 18;
        c.fill(0, top, w, bottom - top, 0x1c2330);
        c.text(4, top + 2, "Hold a key for its small letters", &FONT_6X12, 0x98a4b8, None);
        for (row, keys) in ROWS.iter().enumerate() {
            for (col, key) in keys.chars().enumerate() {
                let (x0, x1) = (col as i32 * w / 10, (col as i32 + 1) * w / 10);
                let y = top + 17 + row as i32 * H;
                c.fill(x0 + 1, y, x1 - x0 - 2, H - 2, 0x2b3444);
                let letters = self.layout().key(key).unwrap_or(vec![key]);
                c.text(x0 + 2, y + 5, &letters[0].to_string(), &FONT_10X20, 0xe8e8e8, None);
                for (i, l) in letters[1..].iter().take(2).enumerate() {
                    c.text(x1 - 8, y + 1 + 12 * i as i32, &l.to_string(), &FONT_6X12, 0xf0c060, None);
                }
            }
        }
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        let _ = fs::remove_file(KEYS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_language(n: usize) -> Keyboard {
        let mut k = Keyboard::new("languages = en uk de ru xx uk # all\n");
        assert_eq!(k.layouts.len(), 4);
        k.cur = n;
        k
    }

    fn typed(k: &mut Keyboard, s: &[u8]) -> String {
        String::from_utf8(k.typed(s)).unwrap()
    }

    #[test]
    fn one_language() {
        let mut k = Keyboard::new("");
        assert_eq!(k.label(), None);
        assert_eq!(typed(&mut k, b"Hello, World;\x1b[A"), "Hello, World;\x1b[A");
    }

    #[test]
    fn ukrainian() {
        let mut k = in_language(1);
        assert_eq!(typed(&mut k, b"Ghbdsn 12"), "Привіт 12");
        assert_eq!(typed(&mut k, b",;."), "бБ.");
        // keys with an escape sequence are none of ours
        assert_eq!(typed(&mut k, b"\x1b[A\x1bOB\x1b[1;3Aa\r"), "\x1b[A\x1bOB\x1b[1;3Aф\r");
        // the "." key pressed again
        assert_eq!(typed(&mut k, b"\x7f,"), "\x7f,");
    }

    #[test]
    fn held() {
        let mut k = in_language(1);
        assert_eq!(typed(&mut k, b"P"), "З");
        assert_eq!(typed(&mut k, HELD), "\x7fХ");
        assert_eq!(typed(&mut k, HELD), "\x7fЇ");
        assert_eq!(typed(&mut k, HELD), "\x7fЗ");
        // a key with one letter, and one that is no letter
        assert_eq!(typed(&mut k, b"q"), "й");
        assert_eq!(typed(&mut k, HELD), "");
        assert_eq!(typed(&mut k, b"1"), "1");
        assert_eq!(typed(&mut k, HELD), "");
        k.cur = 2;
        assert_eq!(typed(&mut k, b"s\x1b[25~"), "s\x7fß");
        assert_eq!(typed(&mut k, b"U\x1b[25~S\x1b[25~"), "U\x7fÜS\x7fß");
    }

    #[test]
    fn alphabets_are_complete() {
        for (l, all) in [
            (2, "абвгґдеєжзиіїйклмнопрстуфхцчшщьюя"),
            (3, "абвгдеёжзийклмнопрстуфхцчшщъыьэюя"),
        ] {
            let keys = LAYOUTS[l].keys;
            let mut has: Vec<char> = keys.iter().flat_map(|k| k.chars().skip(1)).filter(|c| c.is_alphabetic()).collect();
            has.sort();
            let mut all: Vec<char> = all.chars().collect();
            all.sort();
            assert_eq!(has, all);
            // every key once, and all letter keys
            let mut k: Vec<char> = keys.iter().map(|k| k.chars().next().unwrap()).collect();
            k.sort();
            assert_eq!(k.into_iter().collect::<String>(), ",abcdefghijklmnopqrstuvwxyz");
        }
    }
}

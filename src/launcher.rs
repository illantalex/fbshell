//! The home screen: a list of entries, each a command run in the terminal view.
//!
//! Entries come from the first file found of $FBSHELL_LAUNCHER, ~/.config/fbshell/launcher.conf
//! and /etc/fbshell/launcher.conf, one per line: `Name = command`. `@terminal` is a login
//! shell, `@exit` leaves fbshell; `#` starts a comment.

use crate::canvas::Canvas;
use crate::touch::Touch;
use embedded_graphics::mono_font::iso_8859_1::FONT_6X12;
use std::fs;

#[derive(Clone, PartialEq)]
pub enum Action {
    Terminal,
    Command(String),
    Exit,
}

pub struct Entry {
    pub name: String,
    pub action: Action,
}

const ROW_H: i32 = 18;
const BG: u32 = 0x101418;
const FG: u32 = 0xe8e8e8;
const SEL_BG: u32 = 0x2f6fbf;
const PRESSED_BG: u32 = 0x5a96e0;
const DIM: u32 = 0x6c7380;
const RUNNING: u32 = 0x58c46a;

fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| {
            let l = l.split_once('#').map_or(l, |(a, _)| a).trim();
            let (name, cmd) = l.split_once('=')?;
            let (name, cmd) = (name.trim(), cmd.trim());
            if name.is_empty() || cmd.is_empty() {
                return None;
            }
            let action = match cmd {
                "@terminal" => Action::Terminal,
                "@exit" => Action::Exit,
                _ => Action::Command(cmd.to_string()),
            };
            Some(Entry { name: name.to_string(), action })
        })
        .collect()
}

pub fn load() -> Vec<Entry> {
    let mut paths = Vec::new();
    if let Ok(p) = std::env::var("FBSHELL_LAUNCHER") {
        paths.push(p);
    }
    if let Ok(home) = std::env::var("HOME") {
        paths.push(format!("{home}/.config/fbshell/launcher.conf"));
    }
    paths.push("/etc/fbshell/launcher.conf".to_string());
    for p in paths {
        if let Ok(text) = fs::read_to_string(&p) {
            let entries = parse(&text);
            if !entries.is_empty() {
                return entries;
            }
        }
    }
    parse("Terminal = @terminal\nSystem monitor = htop\nExit = @exit\n")
}

pub struct Launcher {
    pub entries: Vec<Entry>,
    pub sel: usize,
    top: usize,
    y0: i32,
    /// entry under a finger that is still down
    pressed: Option<usize>,
}

pub enum Key {
    Up,
    Down,
    Enter,
    Digit(usize),
}

/// Keys in a chunk of terminal input: arrows (also from a jog dial), Enter, digits 1-9.
pub fn keys(input: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            0x1b if i + 2 < input.len() && (input[i + 1] == b'[' || input[i + 1] == b'O') => {
                match input[i + 2] {
                    b'A' => keys.push(Key::Up),
                    b'B' => keys.push(Key::Down),
                    _ => {}
                }
                i += 2;
            }
            b'\r' | b'\n' => keys.push(Key::Enter),
            b'k' => keys.push(Key::Up),
            b'j' => keys.push(Key::Down),
            c @ b'1'..=b'9' => keys.push(Key::Digit((c - b'1') as usize)),
            _ => {}
        }
        i += 1;
    }
    keys
}

impl Launcher {
    pub fn new(entries: Vec<Entry>) -> Launcher {
        Launcher { entries, sel: 0, top: 0, y0: 0, pressed: None }
    }

    fn entry_at(&self, y: i32) -> Option<usize> {
        if y < self.y0 + 4 {
            return None;
        }
        let i = self.top + ((y - self.y0 - 4) / ROW_H) as usize;
        (i < self.entries.len()).then_some(i)
    }

    /// Touch: the entry under the finger is selected, and chosen when it is lifted there.
    pub fn touch(&mut self, t: Touch) -> Option<usize> {
        match t {
            Touch::Down(_, y) | Touch::Move(_, y) => {
                self.pressed = self.entry_at(y);
                if let Some(i) = self.pressed {
                    self.sel = i;
                }
                None
            }
            Touch::Up(_, y) => match (self.pressed.take(), self.entry_at(y)) {
                (Some(a), Some(b)) if a == b => Some(a),
                _ => None,
            },
        }
    }

    /// Handle keys; returns the entry that was chosen.
    pub fn input(&mut self, input: &[u8]) -> Option<usize> {
        let n = self.entries.len();
        for key in keys(input) {
            match key {
                Key::Up => self.sel = (self.sel + n - 1) % n,
                Key::Down => self.sel = (self.sel + 1) % n,
                Key::Enter => return Some(self.sel),
                Key::Digit(d) if d < n => {
                    self.sel = d;
                    return Some(d);
                }
                Key::Digit(_) => {}
            }
        }
        None
    }

    /// `running`: entries whose program is still running (marked, chosen to resume it).
    pub fn draw(&mut self, c: &mut Canvas, y0: i32, running: &[usize]) {
        let font = &FONT_6X12;
        let w = c.w as i32;
        self.y0 = y0;
        c.fill(0, y0, w, c.h as i32 - y0, BG);
        let visible = ((c.h as i32 - y0 - 4) / ROW_H).max(1) as usize;
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + visible {
            self.top = self.sel + 1 - visible;
        }
        for (i, e) in self.entries.iter().enumerate().skip(self.top).take(visible) {
            let y = y0 + 4 + (i - self.top) as i32 * ROW_H;
            let selected = i == self.sel;
            if selected {
                let bg = if self.pressed == Some(i) { PRESSED_BG } else { SEL_BG };
                c.fill(4, y, w - 8, ROW_H - 2, bg);
            }
            let ty = y + (ROW_H - 2 - 12) / 2;
            if i < 9 {
                c.text(10, ty, &(i + 1).to_string(), font, if selected { FG } else { DIM }, None);
            }
            c.text(26, ty, &e.name, font, FG, None);
            if running.contains(&i) {
                c.fill(w - 18, y + (ROW_H - 2) / 2 - 3, 6, 6, RUNNING);
            }
        }
    }
}

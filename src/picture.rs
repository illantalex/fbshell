//! Pictures in the terminal view: a program puts the pixels into a file in /dev/shm and
//! announces them with an escape sequence, fbshell draws them over the program's cells and
//! answers once they are on the display. Without an answer the program is not on screen (the
//! launcher is, or the display is off or locked), so a camera's viewfinder can stop.
//!
//!   ESC ] 7707 ; NAME ; COL ; ROW ; WIDTH ; HEIGHT ; SEQ BEL
//!
//! /dev/shm/NAME (NAME begins with "fbshell-") holds WIDTH x HEIGHT pixels, four bytes each,
//! 0x00RRGGBB in the machine's byte order. COL and ROW are the cell of its top left corner.
//! The answer is ESC [ ? SEQ v; the file is not read any more then. An empty NAME takes the
//! picture away, and so does leaving the alternate screen.

use crate::canvas::Canvas;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;

const START: &[u8] = b"\x1b]7707;";
const LONGEST: usize = 160;
const SIDE_MAX: usize = 1024;

#[derive(Debug, PartialEq)]
pub enum Announced {
    Show { name: String, col: usize, row: usize, w: usize, h: usize, seq: u32 },
    Hide,
}

fn parse(body: &[u8]) -> Option<Announced> {
    let mut it = std::str::from_utf8(body).ok()?.split(';');
    let name = it.next()?.to_string();
    if name.is_empty() {
        return Some(Announced::Hide);
    }
    // only a plain file name of ours: the text can come from anything shown in a terminal
    if !name.starts_with("fbshell-") || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let mut number = || it.next()?.parse::<usize>().ok();
    let (col, row, w, h, seq) = (number()?, number()?, number()?, number()?, number()?);
    if !(1..=SIDE_MAX).contains(&w) || !(1..=SIDE_MAX).contains(&h) || col > SIDE_MAX || row > SIDE_MAX {
        return None;
    }
    Some(Announced::Show { name, col, row, w, h, seq: seq as u32 })
}

/// Takes the announcements out of a program's output, which arrives in pieces.
#[derive(Default)]
pub struct Filter {
    held: Vec<u8>,
}

impl Filter {
    /// The rest of `input` goes to `text`; returns the last announcement in it.
    pub fn feed(&mut self, input: &[u8], text: &mut Vec<u8>) -> Option<Announced> {
        let mut found = None;
        for &b in input {
            if self.held.is_empty() {
                if b == START[0] {
                    self.held.push(b);
                } else {
                    text.push(b);
                }
                continue;
            }
            let n = self.held.len();
            if n < START.len() {
                if b == START[n] {
                    self.held.push(b);
                } else {
                    // something else; it can be the start of another sequence
                    text.append(&mut self.held);
                    if b == START[0] {
                        self.held.push(b);
                    } else {
                        text.push(b);
                    }
                }
            } else if b == 0x07 {
                found = parse(&self.held[START.len()..]).or(found);
                self.held.clear();
            } else if n < LONGEST && b >= 0x20 {
                self.held.push(b);
            } else {
                self.held.clear();
            }
        }
        found
    }
}

pub struct Picture {
    col: usize,
    row: usize,
    w: usize,
    h: usize,
    px: Vec<u32>,
    seq: u32,
    answered: bool,
}

impl Picture {
    /// Read what was announced, into the picture before if it had the same size.
    pub fn load(before: Option<Picture>, name: &str, at: (usize, usize), size: (usize, usize), seq: u32) -> io::Result<Picture> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(format!("/dev/shm/{name}"))?;
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut px = before.map(|p| p.px).unwrap_or_default();
        px.resize(size.0 * size.1, 0);
        // read, not mapped: the program could shorten the file while it is being drawn
        let bytes = unsafe { std::slice::from_raw_parts_mut(px.as_mut_ptr() as *mut u8, px.len() * 4) };
        file.read_exact(bytes)?;
        Ok(Picture { col: at.0, row: at.1, w: size.0, h: size.1, px, seq, answered: false })
    }

    /// Column, row, width and height.
    pub fn area(&self) -> (usize, usize, usize, usize) {
        (self.col, self.row, self.w, self.h)
    }

    /// Draw it on the canvas between the rows `top` and `bottom`, where the program's cells
    /// begin at `top`; returns the canvas rows it covers.
    pub fn draw(&self, c: &mut Canvas, top: usize, bottom: usize, cell: (usize, usize)) -> (usize, usize) {
        let (x0, y0) = (self.col * cell.0, top + self.row * cell.1);
        let bottom = bottom.min(c.h);
        let w = self.w.min(c.w.saturating_sub(x0));
        let y1 = (y0 + self.h).min(bottom).max(y0.min(bottom));
        if w > 0 {
            for (y, line) in (y0..y1).zip(self.px.chunks_exact(self.w)) {
                c.px[y * c.w + x0..][..w].copy_from_slice(&line[..w]);
            }
        }
        (y0.min(bottom), y1)
    }

    pub fn waiting(&self) -> bool {
        !self.answered
    }

    /// What to send to the program once the picture is on the display, the first time.
    pub fn answer(&mut self) -> Option<String> {
        (!std::mem::replace(&mut self.answered, true)).then(|| format!("\x1b[?{}v", self.seq))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcements_in_pieces() {
        let all = b"ab\x1b[1mc\x1b]7707;fbshell-1-0;0;1;240;180;7\x07d\x1b\x1b]0;title\x07e";
        let show = Announced::Show { name: "fbshell-1-0".into(), col: 0, row: 1, w: 240, h: 180, seq: 7 };
        for size in 1..all.len() {
            let (mut f, mut text, mut found) = (Filter::default(), Vec::new(), None);
            for part in all.chunks(size) {
                found = f.feed(part, &mut text).or(found);
            }
            assert_eq!(text, b"ab\x1b[1mcd\x1b\x1b]0;title\x07e");
            assert_eq!(found.as_ref(), Some(&show));
        }
    }

    #[test]
    fn refused() {
        assert_eq!(parse(b""), Some(Announced::Hide));
        for bad in ["fbshell-../x;0;0;1;1;1", "x;0;0;1;1;1", "fbshell-1;0;0;0;1;1", "fbshell-1;0;0;1;5000;1", "fbshell-1;0;0;1"] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn clipped() {
        let mut c = Canvas::new(20, 30);
        let p = Picture { col: 2, row: 1, w: 16, h: 40, px: vec![5; 640], seq: 1, answered: false };
        assert_eq!(p.draw(&mut c, 4, 25, (6, 12)), (16, 25));
        assert_eq!(c.px.iter().filter(|&&p| p == 5).count(), 8 * 9);
        let p = Picture { col: 9, ..p };
        assert_eq!(p.draw(&mut c, 4, 10, (6, 12)), (10, 10));
    }
}

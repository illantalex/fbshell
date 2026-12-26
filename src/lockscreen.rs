//! The lock screen, shown when the display comes back on: a large clock, the date and the
//! battery. The * key and then Enter unlock it; touches do nothing (a phone in a pocket).

use crate::canvas::Canvas;
use crate::status::{local_time, Status, BAR_H};
use embedded_graphics::mono_font::iso_8859_1::{FONT_6X12, FONT_9X15};
use std::time::{Duration, Instant};

const BG: u32 = 0x000000;
const FG: u32 = 0xe8e8e8;
const DIM: u32 = 0x6c7380;
const GOOD: u32 = 0x58c46a;
const LOW: u32 = 0xe05050;
/// Enter within this after *
const ENTER_WITHIN: Duration = Duration::from_secs(3);

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December",
];

/// Seven-segment digits: segments a (top) to g (middle) as bits 0 to 6
const SEGMENTS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
const DIGIT_W: i32 = 40;
const DIGIT_H: i32 = 72;
const STROKE: i32 = 8;
const DIGIT_GAP: i32 = 8;
const COLON_W: i32 = 24;

#[derive(Default)]
pub struct LockScreen {
    /// when * was pressed, if no other key was since
    star_at: Option<Instant>,
}

fn digit(c: &mut Canvas, x: i32, y: i32, d: u8, color: u32) {
    let (w, h, t) = (DIGIT_W, DIGIT_H, STROKE);
    let half = h / 2;
    let upper = half - t / 2 - t; // height of a vertical segment, upper half
    let lower = h - t - (half + t / 2);
    let seg = [
        (x + t, y, w - 2 * t, t),                  // a
        (x + w - t, y + t, t, upper),              // b
        (x + w - t, y + half + t / 2, t, lower),   // c
        (x + t, y + h - t, w - 2 * t, t),          // d
        (x, y + half + t / 2, t, lower),           // e
        (x, y + t, t, upper),                      // f
        (x + t, y + half - t / 2, w - 2 * t, t),   // g
    ];
    for (i, &(sx, sy, sw, sh)) in seg.iter().enumerate() {
        if SEGMENTS[d as usize] & 1 << i != 0 {
            c.fill(sx, sy, sw, sh, color);
        }
    }
}

fn centered(c: &mut Canvas, y: i32, s: &str, font: &embedded_graphics::mono_font::MonoFont, color: u32) {
    let w = font.character_size.width as i32 * s.chars().count() as i32;
    c.text((c.w as i32 - w) / 2, y, s, font, color, None);
}

impl LockScreen {
    /// Fresh, as the display comes on.
    pub fn reset(&mut self) {
        *self = LockScreen::default();
    }

    fn starred(&self) -> bool {
        self.star_at.map_or(false, |t| t.elapsed() < ENTER_WITHIN)
    }

    /// Keys: true when they unlock (* and right after it Enter). A phone's * key may type a
    /// cursor left without Alt, as on the P1i, so that counts as * too.
    pub fn input(&mut self, input: &[u8]) -> bool {
        let mut rest = input;
        while let Some(&b) = rest.first() {
            let (star, len) = match rest {
                [b'*', ..] => (true, 1),
                [0x1b, b'[' | b'O', b'D', ..] => (true, 3),
                [0x1b, b'[' | b'O', _, ..] => (false, 3),
                _ => (false, 1),
            };
            if (b == b'\r' || b == b'\n') && self.starred() {
                return true;
            }
            self.star_at = star.then(Instant::now);
            rest = &rest[len..];
        }
        false
    }

    pub fn draw(&self, c: &mut Canvas, status: &Status) {
        let (w, h) = (c.w as i32, c.h as i32);
        c.fill(0, 0, w, h, BG);
        status.draw(c);
        let tm = local_time();

        let clock_w = 4 * DIGIT_W + 2 * DIGIT_GAP + COLON_W;
        let mut x = (w - clock_w) / 2;
        let y = BAR_H as i32 + 50;
        let digits = [tm.tm_hour / 10, tm.tm_hour % 10, tm.tm_min / 10, tm.tm_min % 10];
        for (i, d) in digits.into_iter().enumerate() {
            digit(c, x, y, d as u8, FG);
            x += DIGIT_W;
            if i == 1 {
                let cx = x + (COLON_W - STROKE) / 2;
                c.fill(cx, y + DIGIT_H / 3 - STROKE / 2, STROKE, STROKE, FG);
                c.fill(cx, y + 2 * DIGIT_H / 3 - STROKE / 2, STROKE, STROKE, FG);
                x += COLON_W;
            } else if i != 3 {
                x += DIGIT_GAP;
            }
        }

        let date = format!(
            "{}, {} {}",
            DAYS[tm.tm_wday.clamp(0, 6) as usize],
            tm.tm_mday,
            MONTHS[tm.tm_mon.clamp(0, 11) as usize]
        );
        let y = y + DIGIT_H + 18;
        centered(c, y, &date, &FONT_9X15, FG);
        if let Some(b) = &status.battery {
            let (text, color) = if b.charging {
                (format!("Charging, {}%", b.percent), GOOD)
            } else {
                (format!("Battery {}%", b.percent), if b.percent <= 15 { LOW } else { DIM })
            };
            centered(c, y + 24, &text, &FONT_6X12, color);
        }

        let (hint, color) = if self.starred() { ("now press Enter", FG) } else { ("press * then Enter", DIM) };
        centered(c, h - 28, hint, &FONT_6X12, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlocks(keys: &[&[u8]]) -> bool {
        let mut l = LockScreen::default();
        keys.iter().any(|k| l.input(k))
    }

    #[test]
    fn star_then_enter_unlocks() {
        assert!(unlocks(&[b"*", b"\r"]));
        assert!(unlocks(&[b"\x1b[D", b"\r"]));
        assert!(unlocks(&[b"\x1b[D\x1b[D\r"])); // held, all read at once
        assert!(unlocks(&[b"\r", b"x", b"*", b"\r"]));
    }

    #[test]
    fn nothing_else_does() {
        assert!(!unlocks(&[b"\r", b"\r", b"\r"]));
        assert!(!unlocks(&[b"\r", b"*"]));
        assert!(!unlocks(&[b"*", b"a", b"\r"]));
        assert!(!unlocks(&[b"\x1b[C", b"\r"])); // the # key
        assert!(!unlocks(&[b"\x1b[D\x1b[A\r"]));
    }

    #[test]
    fn star_expires() {
        let mut l = LockScreen { star_at: Instant::now().checked_sub(ENTER_WITHIN) };
        assert!(!l.input(b"\r"));
    }
}

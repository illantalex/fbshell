//! The lock screen, shown when the display comes back on: a large clock, the date and the
//! battery. A swipe up or Enter twice unlocks it.

use crate::canvas::Canvas;
use crate::status::{local_time, Status, BAR_H};
use crate::touch::Touch;
use embedded_graphics::mono_font::iso_8859_1::{FONT_6X12, FONT_9X15};
use std::time::{Duration, Instant};

const BG: u32 = 0x000000;
const FG: u32 = 0xe8e8e8;
const DIM: u32 = 0x6c7380;
const GOOD: u32 = 0x58c46a;
const LOW: u32 = 0xe05050;
/// How far up a swipe has to go
const UNLOCK_DRAG: i32 = 80;
/// The second Enter within this
const ENTER_AGAIN: Duration = Duration::from_secs(2);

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
    /// where a swipe started, and how far up it is now
    drag: Option<(i32, i32)>,
    enter_at: Option<Instant>,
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

    /// Keys: true when they unlock (Enter twice).
    pub fn input(&mut self, input: &[u8]) -> bool {
        for &b in input {
            if b == b'\r' || b == b'\n' {
                if self.enter_at.map_or(false, |t| t.elapsed() < ENTER_AGAIN) {
                    return true;
                }
                self.enter_at = Some(Instant::now());
            }
        }
        false
    }

    /// Touch: true when a swipe up far enough is let go.
    pub fn touch(&mut self, t: Touch) -> bool {
        match t {
            Touch::Down(_, y) => self.drag = Some((y, 0)),
            Touch::Move(_, y) => {
                if let Some((y0, _)) = self.drag {
                    self.drag = Some((y0, (y0 - y).max(0)));
                }
            }
            Touch::Up(..) => return self.drag.take().map_or(false, |(_, up)| up >= UNLOCK_DRAG),
        }
        false
    }

    pub fn draw(&self, c: &mut Canvas, status: &Status) {
        let (w, h) = (c.w as i32, c.h as i32);
        c.fill(0, 0, w, h, BG);
        status.draw(c);
        // the swipe moves the screen up with the finger
        let up = self.drag.map_or(0, |(_, up)| up.min(UNLOCK_DRAG + 20));
        let tm = local_time();

        let clock_w = 4 * DIGIT_W + 2 * DIGIT_GAP + COLON_W;
        let mut x = (w - clock_w) / 2;
        let y = BAR_H as i32 + 50 - up;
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

        let hint = if self.enter_at.map_or(false, |t| t.elapsed() < ENTER_AGAIN) {
            "press Enter again"
        } else {
            "swipe up or press Enter twice"
        };
        // an arrow over the hint
        let ax = w / 2;
        let ay = h - 50 - up;
        for i in 0..6 {
            c.fill(ax - i, ay + i, 2 * i + 1, 1, DIM);
        }
        c.fill(ax - 1, ay + 6, 3, 8, DIM);
        centered(c, h - 28 - up, hint, &FONT_6X12, DIM);
    }
}

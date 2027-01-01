//! Off-screen frame (0xRRGGBB pixels) with text and rectangles, drawn with embedded-graphics.

use embedded_graphics::mono_font::{iso_8859_15, iso_8859_5, MonoFont, MonoTextStyleBuilder};
use embedded_graphics::pixelcolor::Rgb888;
use embedded_graphics::prelude::*;
use embedded_graphics::text::{Baseline, Text};

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

fn rgb(c: u32) -> Rgb888 {
    Rgb888::new((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// What the Latin-1 fonts show for a character: itself, one that looks like it, or '?'
fn shown(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{2bc}' | '\u{2032}' => '\'',
        '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{2033}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{2022}' => '\u{b7}',
        '\u{2026}' => '.',
        '\u{490}' => '\u{413}',
        '\u{491}' => '\u{433}',
        c => c,
    }
}

/// The font of the same size as the Latin-1 font `font` that has `c`, if that is another one
fn other(font: &MonoFont, c: char) -> Option<&'static MonoFont<'static>> {
    let w = font.character_size.width;
    match c {
        '\u{401}'..='\u{45f}' | '\u{2116}' => Some(match w {
            6 => &iso_8859_5::FONT_6X12,
            9 => &iso_8859_5::FONT_9X15,
            _ => &iso_8859_5::FONT_10X20,
        }),
        '\u{20ac}' | '\u{160}' | '\u{161}' | '\u{17d}' | '\u{17e}' | '\u{152}' | '\u{153}' | '\u{178}' => Some(match w {
            6 => &iso_8859_15::FONT_6X12,
            9 => &iso_8859_15::FONT_9X15,
            _ => &iso_8859_15::FONT_10X20,
        }),
        _ => None,
    }
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, px: vec![0; w * h] }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.clamp(0, self.w as i32) as usize;
        let x1 = (x + w).clamp(0, self.w as i32) as usize;
        let y0 = y.clamp(0, self.h as i32) as usize;
        let y1 = (y + h).clamp(0, self.h as i32) as usize;
        for row in y0..y1 {
            self.px[row * self.w + x0..row * self.w + x1].fill(color);
        }
    }

    /// Rectangle outline, one pixel wide.
    pub fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        self.fill(x, y, w, 1, color);
        self.fill(x, y + h - 1, w, 1, color);
        self.fill(x, y, 1, h, color);
        self.fill(x + w - 1, y, 1, h, color);
    }

    /// Text with its top left corner at (x, y); returns the x after it. The fonts are the Latin-1
    /// ones; Cyrillic and a few more characters come from their sisters of the same size.
    pub fn text(&mut self, x: i32, y: i32, s: &str, font: &MonoFont, fg: u32, bg: Option<u32>) -> i32 {
        if s.is_ascii() {
            return self.run(x, y, s, font, fg, bg);
        }
        let (mut x, mut buf) = (x, [0; 4]);
        for l in s.chars() {
            let c = shown(l);
            let (x0, font) = (x, other(font, c).unwrap_or(font));
            x = self.run(x, y, c.encode_utf8(&mut buf), font, fg, bg);
            if let '\u{490}' | '\u{491}' = l {
                self.upturn(x0, y, x, font, fg);
            }
        }
        x
    }

    /// Makes the letter just drawn from x0 to x1 the one with an upturn, which the fonts lack: a
    /// stroke up from the right end of its top line
    fn upturn(&mut self, x0: i32, y: i32, x1: i32, font: &MonoFont, fg: u32) {
        let at = |x: i32, y: i32| (x as usize) < self.w && (y as usize) < self.h && self.px[y as usize * self.w + x as usize] == fg;
        let end = y + font.character_size.height as i32;
        let Some(top) = (y.max(0)..end).find(|&y| (x0.max(0)..x1).any(|x| at(x, y))) else { return };
        let Some(right) = (x0.max(0)..x1).rev().find(|&x| at(x, top)) else { return };
        let (w, h) = if x1 - x0 > 6 { (if x1 - x0 > 9 { 2 } else { 1 }, 3) } else { (1, 2) };
        self.fill(right + 1 - w, top - h, w, h, fg);
    }

    fn run(&mut self, x: i32, y: i32, s: &str, font: &MonoFont, fg: u32, bg: Option<u32>) -> i32 {
        let mut style = MonoTextStyleBuilder::new().font(font).text_color(rgb(fg));
        if let Some(bg) = bg {
            style = style.background_color(rgb(bg));
        }
        let end = Text::with_baseline(s, Point::new(x, y), style.build(), Baseline::Top)
            .draw(self)
            .unwrap_or(Point::new(x, y));
        end.x
    }
}

impl OriginDimensions for Canvas {
    fn size(&self) -> Size {
        Size::new(self.w as u32, self.h as u32)
    }
}

impl DrawTarget for Canvas {
    type Color = Rgb888;
    type Error = core::convert::Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb888>>>(&mut self, pixels: I) -> Result<(), Self::Error> {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && (p.x as usize) < self.w && (p.y as usize) < self.h {
                self.px[p.y as usize * self.w + p.x as usize] =
                    (c.r() as u32) << 16 | (c.g() as u32) << 8 | c.b() as u32;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_graphics::mono_font::iso_8859_1::{FONT_10X20, FONT_6X12, FONT_9X15};

    fn drawn(s: &str, font: &MonoFont) -> (i32, Vec<u32>) {
        let mut c = Canvas::new(60, 20);
        (c.text(0, 0, s, font, 0xffffff, None), c.px)
    }

    #[test]
    fn letters() {
        for font in [&FONT_6X12, &FONT_9X15, &FONT_10X20] {
            let w = font.character_size.width as i32;
            let unknown = drawn("?", font).1;
            for c in "\u{456}\u{457}\u{454}\u{491}\u{401}\u{44f}\u{2116}\u{20ac}\u{161}\u{e4}".chars() {
                let (end, px) = drawn(&c.to_string(), font);
                assert!(end == w && px != unknown, "{c}");
            }
            // looks the same in both alphabets, and the cells follow each other
            assert_eq!(drawn("\u{410}B\u{2019}", font), drawn("AB'", font));
            assert_eq!(drawn("\u{4e00}", font).1, unknown);
            assert_ne!(drawn("\u{491}", font).1, drawn("\u{433}", font).1);
            assert_ne!(drawn("\u{490}", font).1, drawn("\u{413}", font).1);
        }
    }
}

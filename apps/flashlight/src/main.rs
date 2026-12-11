//! Flashlight: the camera flash LED as a torch, with its brightness. The light goes off when
//! the app is closed.

use fbshell_sdk::device::Led;
use fbshell_sdk::ui::{App, Flow, Frame, Rect};

fn main() -> std::io::Result<()> {
    let led = Led::led(&["torch", "flash"]);
    let mut on = false;
    let mut level = led.as_ref().map_or(1, |l| l.max as i64);
    let apply = |led: &Option<Led>, on: bool, level: i64| {
        if let Some(l) = led {
            let _ = l.set(if on { level as u32 } else { 0 });
        }
    };

    App::new()?.run(|f: &mut Frame| {
        f.header("Flashlight");
        let t = f.theme();
        let Some(l) = &led else {
            f.label(2, 4, "No flashlight LED found", t.bad);
            f.label(2, 6, "(/sys/class/leds/*torch* or *flash*)", t.dim);
            return Flow::Continue;
        };
        let big = Rect::new(4, 3, 32, 11);
        if f.toggle(big, "", on) {
            on = !on;
            apply(&led, on, level);
        }
        let word = if on { "ON" } else { "OFF" };
        let w = Frame::big_text_width(word);
        let color = if on { 0x103010 } else { t.fg };
        f.big_text(big.x + (big.w - w) / 2, big.y + 2, word, color);
        f.label_centered(Rect::new(big.x, big.y + 8, big.w, 1), "tap or Enter", if on { 0x103010 } else { t.dim });

        f.label(4, 16, &format!("Brightness {level}/{}", l.max), t.fg);
        if f.slider(Rect::new(4, 18, 32, 2), &mut level, 1, l.max as i64) && on {
            apply(&led, on, level);
        }
        Flow::Continue
    })?;
    apply(&led, false, 0);
    Ok(())
}

//! The smallest fbshell app: a button and a counter (the README's example).
//! Build: ./build.sh cargo build --release --target armv5te-unknown-linux-gnueabi -p fbshell-sdk --example counter

use fbshell_sdk::ui::{App, Flow, Rect};

fn main() -> std::io::Result<()> {
    let mut count = 0;
    App::new()?.run(|f| {
        f.header("Counter");
        f.label(2, 3, &format!("Pressed {count} times"), f.theme().fg);
        if f.button(Rect::new(2, 6, 36, 3), "Press me") {
            count += 1;
        }
        Flow::Continue
    })
}

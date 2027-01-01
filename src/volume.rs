//! Louder and quieter from everywhere, with Alt + the jog dial or Alt + Up / Down; the bar on top
//! shows the volume for a moment.

use crate::canvas::Canvas;
use crate::status::BAR_H;
use embedded_graphics::mono_font::iso_8859_1::FONT_6X12;
use fbshell_sdk::device::volume::{Output, Volume};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const LOUDER: &[u8] = b"\x1b[1;3A";
const QUIETER: &[u8] = b"\x1b[1;3B";
const SHOWN: Duration = Duration::from_millis(1500);
/// After this the volume is read again: an app can have changed it
const TURN: Duration = Duration::from_secs(2);

/// Input without the volume's keys, and the steps in them
pub fn take(input: &[u8]) -> (Vec<u8>, i32) {
    let (mut out, mut steps, mut rest) = (Vec::with_capacity(input.len()), 0, input);
    while !rest.is_empty() {
        let n = if rest.starts_with(LOUDER) { 1 } else if rest.starts_with(QUIETER) { -1 } else { 0 };
        steps += n;
        if n == 0 {
            out.push(rest[0]);
        }
        rest = &rest[if n == 0 { 1 } else { LOUDER.len() }..];
    }
    (out, steps)
}

pub struct VolumeKeys {
    steps: Sender<i32>,
    now: Arc<Mutex<Option<Volume>>>,
    wake: UnixStream,
    shown: Option<(Option<Volume>, Instant)>,
}

impl VolumeKeys {
    /// The programs that set the volume take a moment: a thread runs them
    pub fn start() -> std::io::Result<VolumeKeys> {
        let (wake, mut done) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        let (steps, todo) = channel::<i32>();
        let now = Arc::new(Mutex::new(None));
        let result = now.clone();
        thread::spawn(move || {
            let mut volume: Option<Volume> = None;
            let mut last = Instant::now();
            while let Ok(mut n) = todo.recv() {
                // what came meanwhile, in one go
                n += todo.try_iter().sum::<i32>();
                if volume.is_none() || last.elapsed() > TURN {
                    volume = Volume::now();
                }
                if volume.as_mut().is_some_and(|v| v.step(n).is_err()) {
                    volume = None; // the headphones are gone, say
                }
                last = Instant::now();
                *result.lock().unwrap() = volume.clone();
                if done.write_all(&[0]).is_err() {
                    return;
                }
            }
        });
        Ok(VolumeKeys { steps, now, wake, shown: None })
    }

    pub fn fd(&self) -> i32 {
        self.wake.as_raw_fd()
    }

    pub fn change(&self, steps: i32) {
        let _ = self.steps.send(steps);
    }

    /// The thread is ready: show what there is now.
    pub fn changed(&mut self) {
        while matches!(self.wake.read(&mut [0; 64]), Ok(n) if n > 0) {}
        self.shown = Some((self.now.lock().unwrap().clone(), Instant::now() + SHOWN));
    }

    /// When the bar on top has to come back
    pub fn until(&self) -> Option<Instant> {
        self.shown.as_ref().map(|s| s.1)
    }

    /// Whether it was time for that
    pub fn expire(&mut self) -> bool {
        self.shown.take_if(|s| Instant::now() >= s.1).is_some()
    }

    /// In place of the bar on top, for a moment after a change
    pub fn draw(&self, c: &mut Canvas) {
        let Some((volume, _)) = &self.shown else { return };
        let w = c.w as i32;
        c.fill(0, 0, w, BAR_H as i32, 0x1c2330);
        let Some(v) = volume else {
            c.text(3, 1, "No volume to change", &FONT_6X12, 0xe8e8e8, None);
            return;
        };
        let name = if let Output::Headphones(_) = v.output { "Headphones" } else { "Volume" };
        let x0 = c.text(3, 1, name, &FONT_6X12, 0xe8e8e8, None) + 6;
        let percent = (v.value - v.min) * 100 / (v.max - v.min).max(1);
        let label = format!("{percent}%");
        let x1 = w - 3 - 6 * 4;
        c.text(w - 3 - 6 * label.len() as i32, 1, &label, &FONT_6X12, 0xe8e8e8, None);
        c.fill(x0, 4, x1 - 6 - x0, 6, 0x3a4456);
        c.fill(x0, 4, (x1 - 6 - x0) * percent as i32 / 100, 6, 0x5a96e0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(take(b"a\x1b[1;3A\x1b[1;3A\x1b[A\x1b[1;3Bb"), (b"a\x1b[Ab".to_vec(), 1));
        assert_eq!(take(b"\x1b"), (b"\x1b".to_vec(), 0));
    }
}

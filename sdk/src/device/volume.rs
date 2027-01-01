//! The volume of what plays now, for keys that work in every app: the connected Bluetooth
//! headphones', or the sound card's (on the P1i the FM radio follows that too).
//!
//! Who changes it with [`Volume::step`] tells the apps, which show it: they ask [`News`].

use super::{bluetooth, mixer};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;

/// Locked by the music player that plays; says where to: "headphones" or "card"
pub const PLAYER: &str = "/run/fbshell-player.lock";
const NEWS: &str = "/run/fbshell-volume";

#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    /// The name of the control
    Card(String),
    /// What [`bluetooth::headphones`] gave
    Headphones(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub output: Output,
    pub value: i64,
    pub min: i64,
    pub max: i64,
}

/// Whether a file with this inode is locked, from /proc/locks: trying to lock it would get in
/// the way of the player
fn locked(locks: &str, inode: u64) -> bool {
    let inode = format!(":{inode}");
    locks.lines().any(|l| l.contains(" FLOCK ") && l.split_whitespace().any(|w| w.ends_with(&inode)))
}

/// Where a music player plays to, if one does: Some(true) to the headphones
fn player() -> Option<bool> {
    let inode = fs::metadata(PLAYER).ok()?.ino();
    locked(&fs::read_to_string("/proc/locks").ok()?, inode)
        .then(|| fs::read_to_string(PLAYER).is_ok_and(|s| s.trim() == "headphones"))
}

/// The next value: about 1 dB where the control is linear, as on the P1i
fn next(value: i64, louder: bool) -> i64 {
    if louder {
        value + (value / 10).max(1)
    } else {
        value - (value / 11).max(1)
    }
}

impl Volume {
    /// None without a sound card that has a volume, and without headphones
    pub fn now() -> Option<Volume> {
        let player = player();
        if player != Some(false) {
            // without a player the radio can be on: it plays on the card
            let radio = player.is_none() && mixer::find(0, "Audio Source").is_some_and(|c| c.value == 1);
            if let Some(pcm) = bluetooth::headphones().filter(|_| !radio) {
                let value = bluetooth::volume(&pcm)?;
                return Some(Volume { output: Output::Headphones(pcm), value, min: 0, max: bluetooth::volume_max() });
            }
        }
        let c = mixer::volume(0)?;
        let mixer::Kind::Integer { min, max } = c.kind else { return None };
        Some(Volume { output: Output::Card(c.name), value: c.value, min, max })
    }

    /// This many steps louder, or quieter if negative
    pub fn step(&mut self, steps: i32) -> io::Result<()> {
        let mut v = self.value;
        for _ in 0..steps.unsigned_abs().min(20) {
            v = match self.output {
                Output::Card(_) => next(v, steps > 0),
                // these are in dB already
                Output::Headphones(_) => v + steps.signum() as i64,
            };
        }
        // never louder because it was above the limit
        let v = if steps > 0 { v.min(self.max).max(self.value.min(self.max)) } else { v.max(self.min).min(self.max) };
        match &self.output {
            Output::Card(name) => mixer::set(0, name, &v.to_string())?,
            Output::Headphones(pcm) => bluetooth::set_volume(pcm, v)?,
        }
        self.value = v;
        let name = if let Output::Card(_) = self.output { "card" } else { "headphones" };
        let _ = fs::write(NEWS, format!("{name} {v}\n"));
        Ok(())
    }
}

/// For an app that shows the volume: whether somebody else changed it
#[derive(Default)]
pub struct News {
    last: String,
}

impl News {
    /// Changes from now on
    pub fn new() -> News {
        News { last: News::read() }
    }

    fn read() -> String {
        // with the time, as the app itself can have changed the volume in between
        let time = fs::metadata(NEWS).map_or((0, 0), |m| (m.mtime(), m.mtime_nsec()));
        format!("{} {time:?}", fs::read_to_string(NEWS).unwrap_or_default())
    }

    /// The new volume, and whether it is the headphones'
    pub fn get(&mut self) -> Option<(bool, i64)> {
        let now = News::read();
        if now == self.last {
            return None;
        }
        let mut words = now.split_whitespace();
        let news = (words.next()? == "headphones", words.next()?.parse().ok()?);
        self.last = now;
        Some(news)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps() {
        // up and down again, everywhere on the way, and not stuck at the start
        let (mut v, mut n) = (0, 0);
        while v < 100 {
            let up = next(v, true);
            assert!(up > v && up <= v + 1 + v / 10);
            assert!((next(up, false) - v).abs() <= 1, "{v} {up}");
            (v, n) = (up, n + 1);
        }
        assert!((25..45).contains(&n), "{n}");
    }

    #[test]
    fn locks() {
        let l = "1: POSIX  ADVISORY  WRITE 812 00:14:91 0 EOF\n2: FLOCK  ADVISORY  WRITE 900 00:14:1234 0 EOF\n";
        assert!(locked(l, 1234));
        assert!(!locked(l, 234));
        assert!(!locked(l, 91));
    }
}

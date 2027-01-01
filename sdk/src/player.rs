//! A ready-made player app: the files in ~/Music and the memory card's Music folder, by folders,
//! with pause, next and previous, volume and output (the sound card's, or connected Bluetooth
//! headphones, chosen by themselves when they connect while nothing plays). Plays on in the
//! background (fbshell's Home); the next track starts when one ends, a folder's last one is
//! followed by the next folder. Letters jump to a name, Back goes up a folder. Shuffle plays the
//! folder that is shown, with all below it, in random order.
//!
//! The app brings the program that plays: its file extensions and a [`Playback`].

use crate::device::bluetooth::{self, FromCard};
use crate::device::mixer::{self, Kind};
use crate::device::volume::{self, News};
use crate::ui::{fit, App, Flow, Frame, Rect};
use std::fs;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ROUTE: &str = "Playback Route";
const SOURCE: &str = "Audio Source";
/// Locked by the player app that plays or is paused, so that no two play at once
/// Folders within folders to look into; the limit is for links that lead in a circle
const DEPTH: u32 = 8;

/// Where a track is to play
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    /// the sound card
    Card,
    /// the sound card, whose sound goes on to Bluetooth headphones: without priority, as a player
    /// that fills the card's long buffer would hold up what the kernel sends to them
    CardToHeadphones,
    /// the ALSA device [`bluetooth::device`]: use [`bluetooth::prioritize`]
    Headphones,
}

/// A track that plays; stops when dropped.
pub trait Playback {
    fn toggle_pause(&mut self);
    fn paused(&self) -> bool;
    /// (seconds played, length if known)
    fn position(&self) -> (f32, Option<f32>);
    fn ended(&mut self) -> bool;
}

fn dirs() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    [format!("{home}/Music"), "/media/card/Music".into(), "/media/card/music".into()]
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

fn extension(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

struct Track {
    path: PathBuf,
    /// the folder below the Music folder: "", "a", "a/b"
    folder: String,
    name: String,
}

fn scan(dir: &Path, folder: &str, depth: u32, extensions: &[&str], out: &mut Vec<Track>) {
    let Ok(d) = fs::read_dir(dir) else { return };
    for e in d.flatten() {
        let path = e.path();
        // without asking for each file, only for links
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink() && path.is_dir());
        if is_dir && depth > 0 {
            let name = e.file_name().to_string_lossy().into_owned();
            let below = if folder.is_empty() { name } else { format!("{folder}/{name}") };
            scan(&path, &below, depth - 1, extensions, out);
        } else if !is_dir && extensions.contains(&extension(&path).as_str()) {
            let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(Track { path, folder: folder.to_string(), name });
        }
    }
}

/// Sorts tracks as the folders show them: by name, whatever the case, folders before files
fn order(t: &Track) -> String {
    let mut key = String::new();
    for f in t.folder.split('/').filter(|f| !f.is_empty()) {
        // the name itself keeps two folders apart that differ only in the case
        key += &format!("\x01{}\0{f}\0", f.to_lowercase());
    }
    key + "\x02" + &t.name.to_lowercase()
}

fn tracks(extensions: &[&str]) -> Vec<Track> {
    let mut found = Vec::new();
    // the same folder can be there twice (Music and music on a FAT card)
    let mut seen = Vec::new();
    for d in dirs() {
        let Ok(m) = fs::metadata(&d) else { continue };
        let id = (m.dev(), m.ino());
        if !seen.contains(&id) {
            seen.push(id);
            scan(&d, "", DEPTH, extensions, &mut found);
        }
    }
    found.sort_by_cached_key(order);
    found
}

/// One row of a folder; the numbers are those of tracks
#[derive(Debug, PartialEq)]
enum Entry {
    /// its path below the Music folder and its first track
    Folder(String, usize),
    Track(usize),
}

impl Entry {
    fn first(&self) -> usize {
        match self {
            Entry::Folder(_, i) | Entry::Track(i) => *i,
        }
    }
}

/// Whether a track is in a folder or below it; "" is the Music folder
fn is_in(t: &Track, folder: &str) -> bool {
    folder.is_empty() || t.folder.strip_prefix(folder).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// What to show of a folder: its entries, and the rows for them
fn listing(tracks: &[Track], folder: &str) -> (Vec<Entry>, Vec<(String, String)>) {
    let (mut entries, mut rows) = (Vec::new(), Vec::new());
    let prefix = if folder.is_empty() { String::new() } else { format!("{folder}/") };
    let mut i = 0;
    while i < tracks.len() {
        let t = &tracks[i];
        if t.folder == folder {
            entries.push(Entry::Track(i));
            rows.push((t.name.clone(), extension(&t.path).to_uppercase()));
        } else if let Some(below) = t.folder.strip_prefix(&prefix) {
            let name = below.split('/').next().unwrap_or(below);
            let path = format!("{prefix}{name}");
            // sorted: all that is in it follows
            let n = tracks[i..].iter().take_while(|t| is_in(t, &path)).count();
            rows.push((name.to_string(), format!("Folder, {n} track{}", if n == 1 { "" } else { "s" })));
            entries.push(Entry::Folder(path, i));
            i += n;
            continue;
        }
        i += 1;
    }
    (entries, rows)
}

/// Tracks in random order, each once before any comes again
struct Shuffle {
    order: Vec<usize>,
    at: usize,
    random: u64,
}

impl Shuffle {
    fn new() -> Shuffle {
        let mut seed = [0u8; 8];
        let _ = fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut seed));
        Shuffle { order: Vec::new(), at: 0, random: u64::from_ne_bytes(seed) | 1 }
    }

    fn mix(&mut self) {
        for i in (1..self.order.len()).rev() {
            // xorshift64
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            self.order.swap(i, (self.random % (i as u64 + 1)) as usize);
        }
        self.at = 0;
    }

    /// Mix a folder and all below it; `first`, if any, comes first, also from elsewhere.
    fn start(&mut self, tracks: &[Track], folder: &str, first: Option<usize>) -> usize {
        self.order = (0..tracks.len()).filter(|&i| Some(i) != first && is_in(&tracks[i], folder)).collect();
        self.mix();
        if let Some(i) = first {
            self.order.insert(0, i);
        }
        self.order.first().copied().unwrap_or(0)
    }

    /// The next track or the one before; after the last they are mixed again.
    fn step(&mut self, forward: bool) -> usize {
        if !forward {
            self.at = self.at.saturating_sub(1);
        } else if self.at + 1 < self.order.len() {
            self.at += 1;
        } else {
            let last = self.order.last().copied();
            self.mix();
            // not the same one twice in a row
            let n = self.order.len();
            if n > 1 && self.order.first().copied() == last {
                self.order.swap(0, n - 1);
            }
        }
        self.order.get(self.at).copied().unwrap_or(0)
    }
}

fn mmss(s: f32) -> String {
    let s = s.max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The sound card plays the FM radio (item 1 of its source control), and nothing else then
fn radio_on() -> bool {
    mixer::find(0, SOURCE).is_some_and(|c| c.value == 1)
}

/// Run the app. `start` plays a file from a second on (as far as the program can).
pub fn run<P: Playback>(
    title: &str,
    extensions: &[&str],
    start: impl Fn(&Path, Output, f32) -> io::Result<P>,
) -> io::Result<()> {
    let tracks = tracks(extensions);
    let mut folder = String::new();
    let (mut entries, mut items) = listing(&tracks, &folder);

    let volume_ctl = mixer::volume(0);
    let mut volume = volume_ctl.as_ref().map_or(0, |c| c.value);
    let mut route = mixer::find(0, ROUTE);

    let (mut sel, mut top) = (0usize, 0usize);
    // before `playing`, so that it ends after it and nothing is heard from the card
    let mut from_card: Option<FromCard> = None;
    let mut playing: Option<(usize, P)> = None;
    let mut started = Instant::now();
    // tracks in a row that ended at once
    let mut failed = 0;
    let mut error = String::new();
    let mut shuffle: Option<Shuffle> = None;

    // not emptied: another player may be using it
    let lock = fs::OpenOptions::new().create(true).write(true).truncate(false).open(volume::PLAYER).ok();
    let flock = |how| lock.as_ref().map_or(true, |l| unsafe { libc::flock(l.as_raw_fd(), how) == 0 });

    // the connected headphones, whether to play there, and their volume
    let mut headphones = bluetooth::headphones();
    let mut wireless = headphones.is_some();
    let mut bt_volume = headphones.as_deref().and_then(bluetooth::volume).unwrap_or(0);
    let bt_max = bluetooth::volume_max();
    let mut news = News::new();
    let mut looked = Instant::now();

    let play = |i: usize,
                bt: Option<&str>,
                from: f32,
                playing: &mut Option<(usize, P)>,
                from_card: &mut Option<FromCard>,
                error: &mut String| {
        *playing = None;
        let radio = radio_on();
        if bt.is_none() && radio {
            *error = "The FM radio is playing: close it".into();
            return;
        }
        if !flock(libc::LOCK_EX | libc::LOCK_NB) {
            *error = "Another player is on: stop it first".into();
            return;
        }
        if let Some(l) = &lock {
            // for the volume keys
            let _ = l.set_len(0).and_then(|()| l.write_all_at(if bt.is_some() { b"headphones" } else { b"card" }, 0));
        }
        if bt.is_none() || radio || from_card.as_mut().is_some_and(|c| !c.runs()) {
            *from_card = None;
        }
        let p = bt.map_or(Ok(()), bluetooth::limit_volume).and_then(|()| {
            if bt.is_some() && !radio && from_card.is_none() {
                *from_card = FromCard::start();
            }
            let output = match (bt, &from_card) {
                (None, _) => Output::Card,
                (_, Some(_)) => Output::CardToHeadphones,
                _ => Output::Headphones,
            };
            start(&tracks[i].path, output, from)
        });
        match p {
            Ok(p) => {
                *playing = Some((i, p));
                error.clear();
            }
            Err(e) => *error = format!("cannot play: {e}"),
        }
    };

    App::new()?.tick(Duration::from_millis(500)).run(|f: &mut Frame| {
        if !folder.is_empty() && f.back() {
            // up, to the folder this one is in
            let up = folder.rsplit_once('/').map_or("", |(d, _)| d).to_string();
            let from = std::mem::replace(&mut folder, up);
            (entries, items) = listing(&tracks, &folder);
            sel = entries.iter().position(|e| matches!(e, Entry::Folder(p, _) if *p == from)).unwrap_or(0);
            top = sel.saturating_sub(2);
        }
        match folder.rsplit('/').next() {
            Some(name) if !name.is_empty() => f.header_with(name, "Back: up"),
            _ => f.header(title),
        }
        let t = f.theme();
        if tracks.is_empty() {
            f.label(2, 3, "No files found in", t.fg);
            for (i, d) in dirs().iter().enumerate() {
                f.label(4, 5 + i as u16, &d.display().to_string(), t.dim);
            }
            return Flow::Continue;
        }
        let ended = playing.as_mut().is_some_and(|(_, p)| p.ended());
        let cut = from_card.as_mut().is_some_and(|c| !c.runs());
        if cut {
            // at once: the card's own outputs would have the next track
            playing = None;
            from_card = None;
            error = "The way to the headphones ended".into();
        }
        if cut || ended && wireless || looked.elapsed() >= Duration::from_secs(5) {
            looked = Instant::now();
            let now = bluetooth::headphones();
            if now != headphones {
                headphones = now;
                bt_volume = headphones.as_deref().and_then(bluetooth::volume).unwrap_or(0);
                if headphones.is_none() && wireless {
                    // never go on aloud on the loudspeaker by itself
                    if playing.take().is_some() || cut {
                        error = "The Bluetooth headphones are gone".into();
                    }
                    wireless = false;
                } else if playing.is_none() {
                    wireless = headphones.is_some();
                }
            }
        }
        match news.get() {
            Some((true, v)) => bt_volume = v,
            Some((false, v)) => volume = v,
            None => {}
        }
        let mut bt = headphones.clone().filter(|_| wireless);
        // next track when one ends
        if ended {
            failed = if started.elapsed() < Duration::from_secs(2) { failed + 1 } else { 0 };
            if failed >= 3 {
                playing = None;
                failed = 0;
                error = "Cannot play: is the sound in use?".into();
            } else if let Some((i, _)) = &playing {
                let next = match &mut shuffle {
                    Some(s) => s.step(true),
                    None => (*i + 1) % tracks.len(),
                };
                play(next, bt.as_deref(), 0.0, &mut playing, &mut from_card, &mut error);
                started = Instant::now();
            }
        }

        f.jump(&items, &mut sel);
        if let Some(i) = f.list(Rect::new(0, 1, 40, 12), &items, &mut sel, &mut top) {
            match &entries[i] {
                Entry::Track(i) => {
                    if let Some(s) = &mut shuffle {
                        s.start(&tracks, &folder, Some(*i));
                    }
                    play(*i, bt.as_deref(), 0.0, &mut playing, &mut from_card, &mut error);
                }
                Entry::Folder(path, _) => {
                    folder = path.clone();
                    (entries, items) = listing(&tracks, &folder);
                    (sel, top) = (0, 0);
                }
            }
        }
        // now playing
        match &playing {
            Some((i, p)) => {
                f.label(1, 13, &fit(&tracks[*i].name, 38), t.fg);
                let (sec, total) = p.position();
                let time = match total {
                    Some(len) => format!("{} / {}", mmss(sec), mmss(len)),
                    None => mmss(sec),
                };
                f.label(1, 14, &time, t.dim);
                if let Some(len) = total {
                    let bar = Rect::new(16, 14, 23, 1);
                    f.fill(bar, t.panel);
                    let done = ((sec / len).clamp(0.0, 1.0) * bar.w as f32) as u16;
                    f.fill(Rect::new(bar.x, bar.y, done, 1), t.accent);
                }
            }
            None => f.label(1, 13, if error.is_empty() { "Stopped" } else { &error }, if error.is_empty() { t.dim } else { t.bad }),
        }

        let mut x = 1;
        let b = [5, 8, 5, 7, 9].map(|w| {
            x += w + 1;
            Rect::new(x - w - 1, 16, w, 3)
        });
        let current = playing.as_ref().map(|(i, _)| *i);
        let step = if f.button(b[0], "|<") { Some(false) } else { None };
        let paused = playing.as_ref().map_or(true, |(_, p)| p.paused());
        let toggle = f.button(b[1], if paused { "Play" } else { "Pause" });
        let step = if f.button(b[2], ">|") { Some(true) } else { step };
        match (current, step) {
            (Some(i), Some(forward)) => {
                let n = tracks.len();
                let next = match &mut shuffle {
                    Some(s) => s.step(forward),
                    None => (i + if forward { 1 } else { n - 1 }) % n,
                };
                play(next, bt.as_deref(), 0.0, &mut playing, &mut from_card, &mut error);
            }
            (None, _) if toggle || step.is_some() => {
                // what is selected; of a folder its first track, or a random one
                let i = match (entries.get(sel), &mut shuffle) {
                    (Some(Entry::Folder(path, _)), Some(s)) => s.start(&tracks, path, None),
                    (Some(Entry::Track(i)), Some(s)) => s.start(&tracks, &folder, Some(*i)),
                    (e, None) => e.map_or(0, Entry::first),
                    (None, _) => 0,
                };
                play(i, bt.as_deref(), 0.0, &mut playing, &mut from_card, &mut error);
            }
            _ => {
                if let (true, Some((_, p))) = (toggle, &mut playing) {
                    p.toggle_pause();
                }
            }
        }
        if f.button(b[3], "Stop") {
            playing = None;
        }
        if f.toggle(b[4], "Shuffle", shuffle.is_some()) {
            shuffle = match shuffle {
                Some(_) => None,
                None => {
                    let mut s = Shuffle::new();
                    if let Some(i) = current {
                        s.start(&tracks, &folder, Some(i));
                    }
                    Some(s)
                }
            };
        }

        if let Some(pcm) = &bt {
            f.label(1, 20, "Vol", t.dim);
            if f.slider(Rect::new(5, 20, 14, 1), &mut bt_volume, 1, bt_max) {
                let _ = bluetooth::set_volume(pcm, bt_volume);
            }
        } else if let Some(c) = &volume_ctl {
            if let Kind::Integer { min, max } = c.kind {
                f.label(1, 20, "Vol", t.dim);
                if f.slider(Rect::new(5, 20, 14, 1), &mut volume, min, max) {
                    let _ = mixer::set(0, &c.name, &volume.to_string());
                }
            }
        }
        if let Some(r) = &mut route {
            if let Kind::Enumerated { items } = r.kind.clone() {
                let outputs = mixer::outputs(&items);
                let n = outputs.len() + headphones.is_some() as usize;
                let mut cols = Rect::new(20, 19, 19, 3).columns(n.max(1) as u16, 1).into_iter();
                let was = wireless;
                for ((i, name), rect) in outputs.into_iter().zip(&mut cols) {
                    let short = match name {
                        _ if name.starts_with("Head") => if n > 2 { "Wired" } else { "Phones" },
                        _ if name.starts_with("Speak") && n > 2 => "Spkr",
                        _ => name,
                    };
                    if f.toggle(rect, short, !wireless && r.value == i as i64) && mixer::set(0, ROUTE, name).is_ok() {
                        r.value = i as i64;
                        wireless = false;
                    }
                }
                if let Some(rect) = cols.next() {
                    if f.toggle(rect, "BT", wireless) {
                        wireless = true;
                    }
                }
                if wireless != was {
                    bt = headphones.clone().filter(|_| wireless);
                    // the other device is another player: go on there where this one was
                    if let Some((i, p)) = &playing {
                        let (i, from, paused) = (*i, p.position().0, p.paused());
                        play(i, bt.as_deref(), from, &mut playing, &mut from_card, &mut error);
                        if let (true, Some((_, p))) = (paused, &mut playing) {
                            p.toggle_pause();
                        }
                    }
                }
            }
        }
        if playing.is_none() {
            from_card = None;
            flock(libc::LOCK_UN);
        }
        Flow::Continue
    })?;
    drop(playing);
    drop(from_card);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_deep_folders() {
        let base = std::env::temp_dir().join(format!("fbshell-scan-{}", std::process::id()));
        let deep = base.join("chiptune/Some Pack/!Group");
        fs::create_dir_all(&deep).unwrap();
        for f in ["a.XM", "b.sid"] {
            fs::write(deep.join(f), "").unwrap();
        }
        fs::write(base.join("c.mod"), "").unwrap();
        let mut found = Vec::new();
        scan(&base, "", DEPTH, &["mod", "xm"], &mut found);
        fs::remove_dir_all(&base).unwrap();
        found.sort_by_cached_key(order);
        let found: Vec<_> = found.iter().map(|t| (t.path.clone(), t.folder.as_str(), t.name.as_str())).collect();
        assert_eq!(
            found,
            [(deep.join("a.XM"), "chiptune/Some Pack/!Group", "a"), (base.join("c.mod"), "", "c")]
        );
    }

    fn track(p: &str) -> Track {
        let (folder, file) = p.rsplit_once('/').unwrap_or(("", p));
        Track { path: p.into(), folder: folder.into(), name: file.split('.').next().unwrap().into() }
    }

    #[test]
    fn shuffles() {
        let t: Vec<Track> = (0..40).map(|i| track(&format!("a/{i}.xm"))).chain([track("ab/x.xm"), track("b.xm")]).collect();
        let mut s = Shuffle::new();
        // each once, the one chosen first, none from another folder
        let mut heard = vec![s.start(&t, "a", Some(7))];
        assert_eq!(heard[0], 7);
        heard.extend((1..40).map(|_| s.step(true)));
        assert_eq!((s.step(false), s.step(true)), (heard[38], heard[39]));
        assert!(heard.windows(2).any(|w| w[1] != w[0] + 1));
        let last = heard[39];
        heard.sort();
        assert_eq!(heard, (0..40).collect::<Vec<_>>());
        // mixed again after the last
        assert_ne!(s.step(true), last);
        // one from elsewhere stays first; the whole Music folder; a folder with one track
        assert_eq!(s.start(&t, "a", Some(41)), 41);
        assert!(s.step(true) < 40);
        assert_eq!(s.step(false), 41);
        assert_eq!(s.step(false), 41);
        s.start(&t, "", None);
        assert_eq!(s.order.len(), 42);
        assert_eq!((s.start(&t, "ab", None), s.step(true)), (40, 40));
    }

    #[test]
    fn folders() {
        let mut t: Vec<Track> =
            ["b.mod", "ab/x.xm", "A.mod", "a/z/2.xm", "a/z/1.xm", "a/c.it", "a b/x.xm"].into_iter().map(track).collect();
        t.sort_by_cached_key(order);
        let (e, rows) = listing(&t, "");
        let names = |rows: &[(String, String)]| rows.iter().map(|r| r.0.clone()).collect::<Vec<_>>();
        assert_eq!(names(&rows), ["a", "a b", "ab", "A", "b"]);
        assert_eq!((rows[0].1.as_str(), rows[2].1.as_str()), ("Folder, 3 tracks", "Folder, 1 track"));
        assert_eq!(rows[3].1, "MOD");
        assert_eq!(e[0], Entry::Folder("a".into(), 0));
        assert_eq!(e[1], Entry::Folder("a b".into(), 3));
        assert_eq!(names(&listing(&t, "a").1), ["z", "c"]);
        let (e, rows) = listing(&t, "a/z");
        assert_eq!(names(&rows), ["1", "2"]);
        assert_eq!(e, [Entry::Track(0), Entry::Track(1)]);
    }
}

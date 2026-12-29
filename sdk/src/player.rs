//! A ready-made player app: the files in ~/Music and the memory card's Music folder, by folders,
//! with pause, next and previous, volume and output (the sound card's, or connected Bluetooth
//! headphones, chosen by themselves when they connect while nothing plays). Plays on in the
//! background (fbshell's Home); the next track starts when one ends, a folder's last one is
//! followed by the next folder. Letters jump to a name, Back goes up a folder.
//!
//! The app brings the program that plays: its file extensions and a [`Playback`].

use crate::device::bluetooth;
use crate::device::mixer::{self, Kind};
use crate::ui::{fit, App, Flow, Frame, Rect};
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ROUTE: &str = "Playback Route";
const SOURCE: &str = "Audio Source";
/// Locked by the player app that plays or is paused, so that no two play at once
const LOCK: &str = "/run/fbshell-player.lock";
/// Folders within folders to look into; the limit is for links that lead in a circle
const DEPTH: u32 = 8;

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
            let inside = |t: &Track| t.folder.strip_prefix(&path).is_some_and(|r| r.is_empty() || r.starts_with('/'));
            let n = tracks[i..].iter().take_while(|t| inside(t)).count();
            rows.push((name.to_string(), format!("Folder, {n} track{}", if n == 1 { "" } else { "s" })));
            entries.push(Entry::Folder(path, i));
            i += n;
            continue;
        }
        i += 1;
    }
    (entries, rows)
}

fn mmss(s: f32) -> String {
    let s = s.max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The sound card plays the FM radio (item 1 of its source control), and nothing else then
fn radio_on() -> bool {
    mixer::find(0, SOURCE).is_some_and(|c| c.value == 1)
}

/// Run the app. `start` plays a file from a second on (as far as the program can), on the sound
/// card or on Bluetooth headphones, a name for [`bluetooth`]'s functions.
pub fn run<P: Playback>(
    title: &str,
    extensions: &[&str],
    start: impl Fn(&Path, Option<&str>, f32) -> io::Result<P>,
) -> io::Result<()> {
    let tracks = tracks(extensions);
    let mut folder = String::new();
    let (mut entries, mut items) = listing(&tracks, &folder);

    let volume_ctl = mixer::volume(0);
    let mut volume = volume_ctl.as_ref().map_or(0, |c| c.value);
    let mut route = mixer::find(0, ROUTE);

    let (mut sel, mut top) = (0usize, 0usize);
    let mut playing: Option<(usize, P)> = None;
    let mut started = Instant::now();
    // tracks in a row that ended at once
    let mut failed = 0;
    let mut error = String::new();

    let lock = fs::File::create(LOCK).ok();
    let flock = |how| lock.as_ref().map_or(true, |l| unsafe { libc::flock(l.as_raw_fd(), how) == 0 });

    // the connected headphones, whether to play there, and their volume
    let mut headphones = bluetooth::headphones();
    let mut wireless = headphones.is_some();
    let mut bt_volume = headphones.as_deref().and_then(bluetooth::volume).unwrap_or(0);
    let bt_max = bluetooth::volume_max();
    let mut looked = Instant::now();

    let play = |i: usize, bt: Option<&str>, from: f32, playing: &mut Option<(usize, P)>, error: &mut String| {
        *playing = None;
        if bt.is_none() && radio_on() {
            *error = "The FM radio is playing: close it".into();
            return;
        }
        if !flock(libc::LOCK_EX | libc::LOCK_NB) {
            *error = "Another player is on: stop it first".into();
            return;
        }
        let p = bt.map_or(Ok(()), bluetooth::limit_volume).and_then(|()| start(&tracks[i].path, bt, from));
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
        if ended && wireless || looked.elapsed() >= Duration::from_secs(5) {
            looked = Instant::now();
            let now = bluetooth::headphones();
            if now != headphones {
                headphones = now;
                bt_volume = headphones.as_deref().and_then(bluetooth::volume).unwrap_or(0);
                if headphones.is_none() && wireless {
                    // never go on aloud on the loudspeaker by itself
                    if playing.take().is_some() {
                        error = "The Bluetooth headphones are gone".into();
                    }
                    wireless = false;
                } else if playing.is_none() {
                    wireless = headphones.is_some();
                }
            }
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
                let next = (*i + 1) % tracks.len();
                play(next, bt.as_deref(), 0.0, &mut playing, &mut error);
                started = Instant::now();
            }
        }

        f.jump(&items, &mut sel);
        if let Some(i) = f.list(Rect::new(0, 1, 40, 12), &items, &mut sel, &mut top) {
            match &entries[i] {
                Entry::Track(i) => play(*i, bt.as_deref(), 0.0, &mut playing, &mut error),
                Entry::Folder(path, _) => {
                    folder = path.clone();
                    (entries, items) = listing(&tracks, &folder);
                    (sel, top) = (0, 0);
                }
            }
        }
        // of a folder that is selected: its first one
        let selected = entries.get(sel).map_or(0, Entry::first);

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

        let b = Rect::new(1, 16, 38, 3).columns(4, 1);
        let current = playing.as_ref().map(|(i, _)| *i);
        if f.button(b[0], "|<") {
            let i = current.map_or(selected, |i| (i + tracks.len() - 1) % tracks.len());
            play(i, bt.as_deref(), 0.0, &mut playing, &mut error);
        }
        let paused = playing.as_ref().map_or(true, |(_, p)| p.paused());
        if f.button(b[1], if paused { "Play" } else { "Pause" }) {
            match &mut playing {
                Some((_, p)) => p.toggle_pause(),
                None => play(selected, bt.as_deref(), 0.0, &mut playing, &mut error),
            }
        }
        if f.button(b[2], ">|") {
            let i = current.map_or(selected, |i| (i + 1) % tracks.len());
            play(i, bt.as_deref(), 0.0, &mut playing, &mut error);
        }
        if f.button(b[3], "Stop") {
            playing = None;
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
                        play(i, bt.as_deref(), from, &mut playing, &mut error);
                        if let (true, Some((_, p))) = (paused, &mut playing) {
                            p.toggle_pause();
                        }
                    }
                }
            }
        }
        if playing.is_none() {
            flock(libc::LOCK_UN);
        }
        Flow::Continue
    })?;
    drop(playing);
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

    #[test]
    fn folders() {
        let track = |p: &str| {
            let (folder, file) = p.rsplit_once('/').unwrap_or(("", p));
            Track { path: p.into(), folder: folder.into(), name: file.split('.').next().unwrap().into() }
        };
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

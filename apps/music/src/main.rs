//! Music player: the files in ~/Music and the memory card's Music folder. MP3 plays through
//! mpg123's remote mode (pause, position), tracker modules (MOD, XM, S3M, IT) through xmp.
//! Plays on in the background (fbshell's Home); the next track starts when one ends.
//! Volume and output route are the sound card's mixer controls.

use fbshell_sdk::device::mixer::{self, Kind};
use fbshell_sdk::ui::{fit, App, Flow, Frame, Rect};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MPEG: &[&str] = &["mp3", "mp2", "mp1"];
const MODULES: &[&str] = &["mod", "xm", "s3m", "it", "mptm", "med", "mtm", "669", "stm"];
const ROUTE: &str = "Playback Route";
const SOURCE: &str = "Audio Source";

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

fn scan(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(d) = fs::read_dir(dir) else { return };
    for e in d.flatten() {
        let p = e.path();
        if p.is_dir() && depth > 0 {
            scan(&p, depth - 1, out);
        } else {
            let ext = extension(&p);
            if MPEG.contains(&ext.as_str()) || MODULES.contains(&ext.as_str()) {
                out.push(p);
            }
        }
    }
}

#[derive(Default)]
struct Position {
    sec: f32,
    total: f32,
    ended: bool,
}

struct Player {
    child: Child,
    /// mpg123's remote control (None: a module player, paused with SIGSTOP)
    control: Option<ChildStdin>,
    pos: Arc<Mutex<Position>>,
    paused: bool,
    /// for module players: time played before the last pause, and since when it plays
    played: Duration,
    since: Instant,
}

impl Player {
    fn start(path: &Path) -> std::io::Result<Player> {
        let pos = Arc::new(Mutex::new(Position::default()));
        if MPEG.contains(&extension(path).as_str()) {
            let mut child = Command::new("mpg123")
                .arg("-R")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let mut control = child.stdin.take();
            if let Some(c) = &mut control {
                writeln!(c, "SILENCE")?;
                writeln!(c, "L {}", path.display())?;
            }
            let out = child.stdout.take();
            let p = pos.clone();
            std::thread::spawn(move || {
                let Some(out) = out else { return };
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    let mut pos = p.lock().unwrap();
                    if let Some(f) = line.strip_prefix("@F ") {
                        let v: Vec<f32> = f.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                        if v.len() == 4 {
                            pos.sec = v[2];
                            pos.total = v[2] + v[3];
                        }
                    } else if line == "@P 0" {
                        pos.ended = true;
                    }
                }
                p.lock().unwrap().ended = true;
            });
            Ok(Player { child, control, pos, paused: false, played: Duration::ZERO, since: Instant::now() })
        } else {
            let child = Command::new("xmp")
                .args(["-q"])
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(Player { child, control: None, pos, paused: false, played: Duration::ZERO, since: Instant::now() })
        }
    }

    fn toggle_pause(&mut self) {
        match &mut self.control {
            Some(c) => {
                let _ = writeln!(c, "P");
            }
            None => {
                let sig = if self.paused { libc::SIGCONT } else { libc::SIGSTOP };
                unsafe { libc::kill(self.child.id() as i32, sig) };
                if self.paused {
                    self.since = Instant::now();
                } else {
                    self.played += self.since.elapsed();
                }
            }
        }
        self.paused = !self.paused;
    }

    /// (seconds played, length if known)
    fn position(&self) -> (f32, Option<f32>) {
        if self.control.is_some() {
            let p = self.pos.lock().unwrap();
            (p.sec, (p.total > 0.0).then_some(p.total))
        } else {
            let t = self.played + if self.paused { Duration::ZERO } else { self.since.elapsed() };
            (t.as_secs_f32(), None)
        }
    }

    fn ended(&mut self) -> bool {
        self.pos.lock().unwrap().ended || matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Some(c) = &mut self.control {
            let _ = writeln!(c, "Q");
        }
        let pid = self.child.id() as i32;
        unsafe {
            libc::kill(pid, libc::SIGCONT);
            libc::kill(pid, libc::SIGTERM);
        }
        let _ = self.child.wait();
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

fn main() -> std::io::Result<()> {
    let mut tracks = Vec::new();
    for d in dirs() {
        scan(&d, 2, &mut tracks);
    }
    // the same folder can be listed twice (Music and music on a FAT card): one per file
    let mut seen = std::collections::HashSet::new();
    tracks.retain(|p| fs::metadata(p).map_or(true, |m| seen.insert((m.dev(), m.ino()))));
    tracks.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let items: Vec<(String, String)> = tracks
        .iter()
        .map(|p| {
            let name = p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let kind = if MPEG.contains(&extension(p).as_str()) { "MP3" } else { "module" };
            (name, format!("{kind}, {}", p.parent().map(|d| d.display().to_string()).unwrap_or_default()))
        })
        .collect();

    let volume_ctl = mixer::volume(0);
    let mut volume = volume_ctl.as_ref().map_or(0, |c| c.value);
    let mut route = mixer::find(0, ROUTE);

    let (mut sel, mut top) = (0usize, 0usize);
    let mut playing: Option<(usize, Player)> = None;
    let mut error = String::new();

    let play = |i: usize, playing: &mut Option<(usize, Player)>, error: &mut String| {
        *playing = None;
        if radio_on() {
            *error = "The FM radio is playing: close it".into();
            return;
        }
        match Player::start(&tracks[i]) {
            Ok(p) => {
                *playing = Some((i, p));
                error.clear();
            }
            Err(e) => *error = format!("cannot play: {e}"),
        }
    };

    App::new()?.tick(Duration::from_millis(500)).run(|f: &mut Frame| {
        f.header("Music");
        let t = f.theme();
        if items.is_empty() {
            f.label(2, 3, "No music found in", t.fg);
            for (i, d) in dirs().iter().enumerate() {
                f.label(4, 5 + i as u16, &d.display().to_string(), t.dim);
            }
            return Flow::Continue;
        }
        // next track when one ends
        if let Some((i, p)) = &mut playing {
            if p.ended() {
                let next = (*i + 1) % tracks.len();
                play(next, &mut playing, &mut error);
            }
        }

        if let Some(i) = f.list(Rect::new(0, 1, 40, 12), &items, &mut sel, &mut top) {
            play(i, &mut playing, &mut error);
        }

        // now playing
        match &playing {
            Some((i, p)) => {
                f.label(1, 13, &fit(&items[*i].0, 38), t.fg);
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
            let i = current.map_or(sel, |i| (i + tracks.len() - 1) % tracks.len());
            play(i, &mut playing, &mut error);
        }
        let paused = playing.as_ref().map_or(true, |(_, p)| p.paused);
        if f.button(b[1], if paused { "Play" } else { "Pause" }) {
            match &mut playing {
                Some((_, p)) => p.toggle_pause(),
                None => play(sel, &mut playing, &mut error),
            }
        }
        if f.button(b[2], ">|") {
            let i = current.map_or(sel, |i| (i + 1) % tracks.len());
            play(i, &mut playing, &mut error);
        }
        if f.button(b[3], "Stop") {
            playing = None;
        }

        if let Some(c) = &volume_ctl {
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
                let cols = Rect::new(20, 19, 19, 3).columns(outputs.len().max(1) as u16, 1);
                for ((i, name), rect) in outputs.into_iter().zip(cols) {
                    let short = if name.starts_with("Head") { "Phones" } else { name };
                    if f.toggle(rect, short, r.value == i as i64) && mixer::set(0, ROUTE, name).is_ok() {
                        r.value = i as i64;
                    }
                }
            }
        }
        Flow::Continue
    })?;
    drop(playing);
    Ok(())
}

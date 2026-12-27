//! Sound recorder: the microphone into Opus files (WAV without libopus, or if chosen), with a
//! list to play, rename and delete them.
//! Records on in the background (fbshell's Home) and with the display off. The rates offered
//! are the sound card's.
//!
//! /etc/fbshell/recorder.conf (optional), `name = value` lines: `before` and `after`, commands
//! around each recording for phones whose microphone has to be switched on; `folder`, where
//! the recordings go.

use fbshell_sdk::device::mixer::{self, Kind};
use fbshell_sdk::device::opus;
use fbshell_sdk::device::sound::{self, Format, Playing, Recorder, Recording};
use fbshell_sdk::ui::{fit, App, Flow, Frame, Rect};
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const CONF: &str = "/etc/fbshell/recorder.conf";
const CARD: &str = "/media/card";

#[derive(Default, Debug, PartialEq)]
struct Conf {
    before: Option<String>,
    after: Option<String>,
    folder: Option<PathBuf>,
}

fn parse_conf(text: &str) -> Conf {
    let mut c = Conf::default();
    for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let Some((name, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match name.trim() {
            "before" => c.before = Some(value.into()),
            "after" => c.after = Some(value.into()),
            "folder" => c.folder = Some(value.into()),
            _ => {}
        }
    }
    c
}

/// On the memory card if one is mounted, else in the home folder.
fn default_folder() -> PathBuf {
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    if mounts.lines().any(|l| l.split(' ').nth(1) == Some(CARD)) {
        return Path::new(CARD).join("Recordings");
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join("Recordings")
}

struct Item {
    path: PathBuf,
    name: String,
    seconds: f32,
    detail: String,
}

fn scan(folder: &Path) -> Vec<Item> {
    let mut v: Vec<(SystemTime, Item)> = Vec::new();
    for e in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = e.path();
        if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav") || x.eq_ignore_ascii_case("opus")) {
            continue;
        }
        let (Ok(meta), Some(info)) = (e.metadata(), sound::info(&path)) else { continue };
        let format = if info.format == Format::Opus { "Opus" } else { "WAV" };
        let detail = format!("{}  {} kHz {format}  {}", time(info.seconds), info.rate / 1000, size(meta.len()));
        let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        v.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), Item { path, name, seconds: info.seconds, detail }));
    }
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.name.cmp(&a.1.name)));
    v.into_iter().map(|(_, i)| i).collect()
}

fn time(s: f32) -> String {
    let s = s.max(0.0) as u32;
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..=1_048_575 => format!("{} KB", bytes.div_ceil(1024)),
        _ => format!("{:.1} MB", bytes as f32 / 1_048_576.0),
    }
}

/// "2026-12-27 19.05.12": the local time, as a name FAT takes too
fn stamp() -> String {
    let mut buf = [0u8; 64];
    let n = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%Y-%m-%d %H.%M.%S".as_ptr(), &tm)
    };
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// Seconds that still fit into the folder's file system
fn room(folder: &Path, bytes_per_second: u32) -> Option<f32> {
    let existing = folder.ancestors().find(|p| p.exists())?;
    let c = CString::new(existing.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as f64 * st.f_frsize as f64 / bytes_per_second as f64) as f32)
}

/// A new name for a recording as a file name, or why it cannot be one.
fn file_name(name: &str, extension: &str) -> Result<String, &'static str> {
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() || name.starts_with('.') {
        return Err("Not a name");
    }
    if name.chars().any(|c| c.is_control() || "/\\:*?\"<>|".contains(c)) {
        return Err("Not allowed: / \\ : * ? \" < > |");
    }
    Ok(format!("{name}.{extension}"))
}

fn bar(f: &mut Frame, r: Rect, part: f32, color: fbshell_sdk::ui::Color) {
    let panel = f.theme().panel;
    f.fill(r, panel);
    let done = (part.clamp(0.0, 1.0) * r.w as f32).round() as u16;
    f.fill(Rect::new(r.x, r.y, done, r.h), color);
}

enum Page {
    Main,
    Delete,
    Rename(String),
}

fn main() -> std::io::Result<()> {
    let conf = parse_conf(&fs::read_to_string(CONF).unwrap_or_default());
    let folder = conf.folder.clone().unwrap_or_else(default_folder);
    let rates = sound::capture_rates(0);
    let mut rate = rates.first().copied().unwrap_or(8000);
    let mut format = if opus::available() { Format::Opus } else { Format::Wav };
    let volume_ctl = mixer::volume(0);
    let mut volume = volume_ctl.as_ref().map_or(0, |c| c.value);

    let mut list = scan(&folder);
    let mut items: Vec<(String, String)> = Vec::new();
    let mut changed = true;
    let (mut sel, mut top) = (0usize, 0usize);
    let mut page = Page::Main;
    let mut recorder: Option<Recorder> = None;
    let mut playing: Option<(PathBuf, f32, Playing)> = None;
    let mut message = String::new();

    let app = App::new()?.tick(Duration::from_millis(250));
    app.run(|f: &mut Frame| {
        f.header("Recorder");
        let t = f.theme();

        // recording, or being ended
        if let Some(r) = &recorder {
            if r.finished() {
                message = r.error().unwrap_or_else(|| format!("Saved, {}", time(r.seconds())));
                recorder = None;
                list = scan(&folder);
                changed = true;
                (sel, top) = (0, 0);
            }
        }
        if let Some(r) = &recorder {
            let stop = f.button(Rect::new(1, 16, 38, 4), if r.stopping() { "Saving..." } else { "Stop" });
            // Back ends the recording, not the app
            if stop || f.back() {
                r.stop();
            }
            let elapsed = time(r.seconds());
            let x = 40u16.saturating_sub(Frame::big_text_width(&elapsed)) / 2;
            f.big_text(x, 3, &elapsed, if r.running() { t.bad } else { t.dim });
            let state = match (r.stopping(), r.running()) {
                (true, _) => "Saving",
                (_, true) => "Recording",
                _ => "Switching the microphone on",
            };
            f.label_centered(Rect::new(0, 9, 40, 1), state, t.fg);
            bar(f, Rect::new(2, 11, 36, 1), r.level(), t.accent);
            let name = r.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            f.label_centered(Rect::new(0, 13, 40, 1), &fit(&name, 38), t.dim);
            if let Some(s) = room(&folder, format.bytes_per_second(rate)) {
                f.label_centered(Rect::new(0, 21, 40, 1), &format!("{} kHz, room for {}", rate / 1000, time(s)), t.dim);
            }
            return Flow::Continue;
        }

        if changed {
            items = list.iter().map(|i| (i.name.clone(), i.detail.clone())).collect();
            sel = sel.min(items.len().saturating_sub(1));
            changed = false;
        }
        if playing.as_mut().is_some_and(|(_, _, p)| p.ended()) {
            playing = None;
        }

        let mut next = None;
        match &mut page {
            Page::Delete => {
                f.label(2, 4, "Delete this recording?", t.fg);
                f.label(2, 6, &fit(&items[sel].0, 36), t.accent);
                f.label(2, 7, &items[sel].1, t.dim);
                let b = Rect::new(2, 11, 36, 3).columns(2, 2);
                if f.button(b[0], "Keep") || f.back() {
                    next = Some(Page::Main);
                }
                if f.button(b[1], "Delete") {
                    message = match fs::remove_file(&list[sel].path) {
                        Ok(()) => "Deleted".into(),
                        Err(e) => format!("Not deleted: {e}"),
                    };
                    list = scan(&folder);
                    changed = true;
                    next = Some(Page::Main);
                }
            }
            Page::Rename(name) => {
                f.label(2, 4, "New name", t.fg);
                let entered = f.input(Rect::new(2, 6, 36, 1), name, false);
                let b = Rect::new(2, 11, 36, 3).columns(2, 2);
                if f.button(b[0], "Rename") || entered {
                    let old = &list[sel].path;
                    let extension = old.extension().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
                    let result = file_name(name, &extension).map_err(str::to_string).and_then(|n| {
                        let new = old.with_file_name(n);
                        if &new == old {
                            return Ok(());
                        }
                        if new.exists() {
                            return Err("There is one with that name".into());
                        }
                        fs::rename(old, &new).map_err(|e| e.to_string())
                    });
                    match result {
                        Ok(()) => {
                            message.clear();
                            list = scan(&folder);
                            changed = true;
                            next = Some(Page::Main);
                        }
                        Err(e) => message = e,
                    }
                }
                if f.button(b[1], "Cancel") || f.back() {
                    message.clear();
                    next = Some(Page::Main);
                }
                f.label(2, 8, &fit(&message, 36), t.bad);
            }
            Page::Main => {
                // first, so that it has the focus: Enter records
                let b = Rect::new(1, 14, 38, 3).columns(4, 1);
                if f.button(b[0], "Record") {
                    playing = None;
                    let path = folder.join(format!("{}.{}", stamp(), format.extension()));
                    let how = Recording {
                        card: 0,
                        rate,
                        format,
                        before: conf.before.clone(),
                        after: conf.after.clone(),
                    };
                    match Recorder::start(&path, how) {
                        Ok(r) => recorder = Some(r),
                        Err(e) => message = format!("Cannot record: {e}"),
                    }
                }
                let mut play = false;
                if f.button(b[1], if playing.is_some() { "Stop" } else { "Play" }) {
                    play = playing.take().is_none();
                }
                if f.button(b[2], "Rename") && !items.is_empty() {
                    playing = None;
                    message.clear();
                    next = Some(Page::Rename(items[sel].0.clone()));
                }
                if f.button(b[3], "Delete") && !items.is_empty() {
                    playing = None;
                    next = Some(Page::Delete);
                }
                if items.is_empty() {
                    f.label(2, 3, "No recordings yet in", t.fg);
                    f.label(2, 5, &fit(&folder.display().to_string(), 36), t.dim);
                } else if f.list(Rect::new(0, 1, 40, 10), &items, &mut sel, &mut top).is_some() {
                    play = true;
                }
                if play && !items.is_empty() {
                    playing = None;
                    match Playing::start(&list[sel].path) {
                        Ok(p) => {
                            playing = Some((list[sel].path.clone(), list[sel].seconds, p));
                            message.clear();
                        }
                        Err(e) => message = format!("Cannot play: {e}"),
                    }
                }
                match &playing {
                    Some((path, len, p)) => {
                        let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        f.label(1, 11, &fit(&name, 38), t.fg);
                        let sec = p.seconds().min(*len);
                        f.label(1, 12, &format!("{} / {}", time(sec), time(*len)), t.dim);
                        bar(f, Rect::new(18, 12, 21, 1), sec / len.max(0.1), t.accent);
                    }
                    None => f.label(1, 11, &fit(&message, 38), t.fg),
                }
                if let Some(c) = &volume_ctl {
                    if let Kind::Integer { min, max } = c.kind {
                        f.label(1, 18, "Vol", t.dim);
                        if f.slider(Rect::new(5, 18, 34, 1), &mut volume, min, max) {
                            let _ = mixer::set(0, &c.name, &volume.to_string());
                        }
                    }
                }
                if rates.is_empty() {
                    f.label(1, 20, "The sound card cannot record", t.bad);
                } else {
                    // the rates if there is a choice, and Opus or not
                    let choice = if rates.len() > 1 { &rates[..] } else { &[] };
                    let count = choice.len() + opus::available() as usize;
                    let r = Rect::new(1, 20, 38, 3).columns(count.max(1) as u16, 1);
                    for (r, rect) in choice.iter().zip(&r) {
                        if f.toggle(*rect, &format!("{} kHz", r / 1000), rate == *r) {
                            rate = *r;
                        }
                    }
                    if opus::available() && f.toggle(r[count - 1], "Opus", format == Format::Opus) {
                        format = if format == Format::Opus { Format::Wav } else { Format::Opus };
                    }
                }
            }
        }
        if let Some(p) = next {
            page = p;
            f.set_focus(0);
        }
        Flow::Continue
    })
    // dropping the recorder ends a recording and waits until its file is complete
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf() {
        let c = parse_conf("# before = no\nbefore = a b=c\n after=d\nfolder =\n");
        assert_eq!(c, Conf { before: Some("a b=c".into()), after: Some("d".into()), folder: None });
    }

    #[test]
    fn names() {
        assert_eq!(file_name(" Song 1. ", "opus"), Ok("Song 1.opus".into()));
        assert!(["a/b", " ", ".."].iter().all(|n| file_name(n, "wav").is_err()));
    }

    #[test]
    fn times() {
        assert_eq!((time(0.0), time(61.9), time(3725.0)), ("0:00".into(), "1:01".into(), "1:02:05".into()));
        assert_eq!((size(1), size(3 << 20)), ("1 KB".into(), "3.0 MB".into()));
    }
}

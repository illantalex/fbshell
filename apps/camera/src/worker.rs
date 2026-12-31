//! The camera's own thread: viewfinder, focus, photos, and showing photos already taken.
//! The camera is on only while the viewfinder is on the display: fbshell says so after each
//! picture, and without that answer the camera is switched off until it comes.

use fbshell_sdk::device::camera::{Camera, FlashFault, Focus, JPEG, NV12};
use fbshell_sdk::device::power;
use fbshell_sdk::device::sound::stamp;
use fbshell_sdk::image::{self, Image, Scaler};
use fbshell_sdk::picture::Picture;
use fbshell_sdk::ui::Waker;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// fbshell answers within a frame or two if the picture is on the display
const ANSWER: Duration = Duration::from_secs(1);
/// A photo is shown for this long before the viewfinder comes back
const REVIEW: Duration = Duration::from_millis(1500);
/// After this the camera may point at something else: focus again before a photo
const FOCUS_HOLDS: Duration = Duration::from_secs(5);

/// No flash from this battery level down: the P1i warns of a low battery here
const FLASH_BATTERY: u8 = 20;

/// Why the flash must not be used now.
pub fn no_flash() -> Option<String> {
    no_flash_at(power::battery_percent())
}

fn no_flash_at(battery: Option<u8>) -> Option<String> {
    match battery {
        Some(p) if p > FLASH_BATTERY => None,
        Some(p) => Some(format!("battery at {p}%")),
        None => Some("battery level unknown".into()),
    }
}

/// The P1i's camera sits sideways: its picture is upright while the phone lies on its left
/// side, the camera key on top. On the display it is always turned clockwise.
pub const SIDEWAYS: bool = true;

pub enum Msg {
    /// from fbshell: this picture is on the display
    Shown(u32),
    Focus,
    Photo(Shot),
    Set(u32, i32),
    /// show a photo instead of the viewfinder
    View(PathBuf),
    /// neither: there is no photo
    Empty,
    Viewfinder,
    Quit,
}

#[derive(Clone, Copy)]
pub struct Shot {
    pub size: (usize, usize),
    /// upright after this many quarter turns clockwise
    pub turns: u8,
    pub flash: bool,
}

/// What the user interface shows of the thread.
#[derive(Default)]
pub struct State {
    pub busy: Option<&'static str>,
    pub message: String,
    /// the camera does not work: why
    pub failed: Option<String>,
    /// photos saved so far
    pub saved: u32,
}

pub struct Worker {
    pub camera: Camera,
    pub picture: Picture,
    pub state: Arc<Mutex<State>>,
    pub waker: Waker,
    pub folder: PathBuf,
    /// the display area for both: its cell, and the size in pixels of the viewfinder and of a
    /// photo in the list
    pub at: (u16, u16),
    pub size: (usize, usize),
    pub view: (usize, usize),
}

enum Next {
    Msg(Msg),
    Timeout,
    Go,
}

#[derive(Default)]
struct Status {
    /// number of the picture without an answer yet
    unanswered: Option<u32>,
    /// not on the display
    hidden: bool,
    /// the viewfinder is not wanted: a photo is shown, or the camera failed
    paused: bool,
    review: Option<Instant>,
    focusing: Option<Instant>,
    focused: Option<(Focus, Instant)>,
    /// take this one once focused
    photo: Option<Shot>,
    settings: Vec<(u32, i32)>,
}

impl Worker {
    fn tell(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
        self.waker.wake();
    }

    fn next(&self, rx: &Receiver<Msg>, s: &Status) -> Next {
        let timeout = match (s.unanswered, s.review) {
            _ if s.hidden || s.paused => return rx.recv().map_or(Next::Msg(Msg::Quit), Next::Msg),
            (Some(_), _) => ANSWER,
            (None, Some(until)) => until.saturating_duration_since(Instant::now()),
            (None, None) => {
                return match rx.try_recv() {
                    Ok(m) => Next::Msg(m),
                    Err(TryRecvError::Empty) => Next::Go,
                    Err(TryRecvError::Disconnected) => Next::Msg(Msg::Quit),
                }
            }
        };
        match rx.recv_timeout(timeout) {
            Ok(m) => Next::Msg(m),
            Err(RecvTimeoutError::Timeout) => Next::Timeout,
            Err(RecvTimeoutError::Disconnected) => Next::Msg(Msg::Quit),
        }
    }

    pub fn run(mut self, rx: Receiver<Msg>) {
        let mut s = Status::default();
        let scaler = Scaler::new(self.camera.viewfinder, self.size, SIDEWAYS);
        let (mut frame, mut image) = (Vec::new(), Image::default());
        loop {
            match self.next(&rx, &s) {
                Next::Msg(Msg::Quit) => return,
                Next::Msg(Msg::Shown(n)) => {
                    if s.unanswered == Some(n) {
                        s.unanswered = None;
                        s.hidden = false;
                    }
                }
                Next::Msg(m) => {
                    s.review = None;
                    self.handle(m, &mut s);
                }
                Next::Timeout if s.unanswered.is_some() => {
                    s = Status { unanswered: s.unanswered, hidden: true, settings: s.settings, ..Status::default() };
                    self.camera.stop();
                    self.tell(|t| t.busy = None);
                }
                Next::Timeout => s.review = None,
                Next::Go => {
                    if let Err(e) = self.viewfinder(&mut s, &scaler, &mut frame, &mut image) {
                        self.fail(&mut s, e);
                    }
                }
            }
        }
    }

    fn handle(&mut self, m: Msg, s: &mut Status) {
        match m {
            Msg::Focus if s.focusing.is_none() && !s.paused => self.start_focus(s),
            Msg::Photo(shot) if !s.paused => {
                s.photo = Some(shot);
                let fresh = s.focused.is_some_and(|(_, t)| t.elapsed() < FOCUS_HOLDS);
                if s.focusing.is_none() && !fresh {
                    self.start_focus(s);
                }
            }
            Msg::Set(id, value) => {
                // only the last of a slider's many: each takes the camera a while
                s.settings.retain(|(i, _)| *i != id);
                s.settings.push((id, value));
            }
            Msg::View(path) => {
                self.camera.stop();
                *s = Status { paused: true, settings: std::mem::take(&mut s.settings), ..Status::default() };
                self.tell(|t| t.busy = Some("Opening"));
                let small = fs::read(&path).ok().and_then(|d| {
                    let i = image::jpeg(&d, enough(self.view.0))?;
                    Some(i.fitted(self.view.0, self.view.1, image::turns(&d)))
                });
                let message = if small.is_some() { "" } else { "This file cannot be shown" };
                let _ = self.show(s, &small.unwrap_or_else(|| Image::default().fitted(self.view.0, self.view.1, 0)));
                self.tell(|t| (t.busy, t.message) = (None, message.into()));
            }
            Msg::Empty => {
                self.camera.stop();
                *s = Status { paused: true, settings: std::mem::take(&mut s.settings), ..Status::default() };
                let _ = self.picture.hide();
                self.tell(|t| *t = State { saved: t.saved, ..State::default() });
            }
            Msg::Viewfinder => {
                *s = Status { settings: std::mem::take(&mut s.settings), ..Status::default() };
                self.tell(|t| *t = State { saved: t.saved, ..State::default() });
            }
            _ => {}
        }
    }

    fn fail(&mut self, s: &mut Status, e: io::Error) {
        self.camera.stop();
        let _ = self.picture.hide();
        *s = Status { paused: true, settings: std::mem::take(&mut s.settings), ..Status::default() };
        let why = match e.raw_os_error() {
            Some(libc::EBUSY) => "Another program is using it".into(),
            _ => e.to_string(),
        };
        self.tell(|t| (t.busy, t.failed) = (None, Some(why)));
    }

    fn show(&mut self, s: &mut Status, i: &Image) -> io::Result<()> {
        s.unanswered = Some(self.picture.show(self.at.0, self.at.1, i.w, &i.px)?);
        Ok(())
    }

    fn start_focus(&mut self, s: &mut Status) {
        s.focused = None;
        if !self.camera.can_focus() {
            s.focused = Some((Focus::Sharp, Instant::now()));
        } else if self.camera.streaming() && self.camera.start_focus().is_ok() {
            s.focusing = Some(Instant::now());
            self.tell(|t| (t.busy, t.message) = (Some("Focusing"), String::new()));
        } else {
            // not from here: the camera focuses by itself before a photo
            s.focused = s.photo.map(|_| (Focus::Failed, Instant::now()));
        }
    }

    /// One frame of the viewfinder, or the photo that waits for the focus.
    fn viewfinder(&mut self, s: &mut Status, scaler: &Scaler, frame: &mut Vec<u8>, image: &mut Image) -> io::Result<()> {
        for (id, value) in s.settings.drain(..) {
            let _ = self.camera.set(id, value);
        }
        if let (Some(shot), true) = (s.photo, s.focusing.is_none()) {
            return self.photo(s, shot);
        }
        if !self.camera.streaming() {
            self.tell(|t| t.busy = Some("Starting"));
            self.camera.start(NV12, self.camera.viewfinder, 3)?;
            self.tell(|t| t.busy = None);
        }
        match self.camera.frame(Duration::from_secs(3), frame) {
            Ok(true) => {}
            Ok(false) => return Err(io::Error::new(io::ErrorKind::TimedOut, "The camera sends no pictures")),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Ok(()), // the next one, then
            Err(e) => return Err(e),
        }
        // the driver takes a moment to say "busy"
        if s.focusing.is_some_and(|t| t.elapsed() > Duration::from_millis(200)) {
            let f = self.camera.focus();
            if f != Focus::Busy {
                s.focusing = None;
                s.focused = Some((f, Instant::now()));
                let message = if f == Focus::Sharp { "Sharp" } else { "Not sharp: too close or too dark?" };
                self.tell(|t| (t.busy, t.message) = (None, message.into()));
            }
        }
        if scaler.nv12(frame, image) {
            let color = match (s.focusing, s.focused) {
                (Some(_), _) => Some(0xf0d040),
                (_, Some((Focus::Sharp, t))) if t.elapsed() < FOCUS_HOLDS => Some(0x58c46a),
                (_, Some((Focus::Failed, t))) if t.elapsed() < FOCUS_HOLDS => Some(0xe05050),
                _ => None,
            };
            if let Some(c) = color {
                corners(image, c);
            }
            self.show(s, image)?;
        }
        Ok(())
    }

    fn photo(&mut self, s: &mut Status, shot: Shot) -> io::Result<()> {
        (s.photo, s.focused) = (None, None);
        self.tell(|t| (t.busy, t.message) = (Some("Taking the photo, hold still"), String::new()));
        let mut dark = shot.flash.then(no_flash).flatten();
        let flash = shot.flash && dark.is_none();
        // off too: another program may have left it on
        if self.camera.set_flash(flash).is_err() && flash {
            dark = Some("it does not work".into());
        }
        let started = self.camera.start(JPEG, shot.size, 1);
        if started.is_err() && flash {
            let _ = self.camera.set_flash(false);
        }
        started?;
        let mut data = Vec::new();
        // focusing in the dark takes the camera's own way a few seconds; one frame may be damaged
        let taken = (0..3).any(|_| matches!(self.camera.frame(Duration::from_secs(8), &mut data), Ok(true)));
        self.camera.stop();
        if flash {
            // also what the camera does for other programs
            let _ = self.camera.set_flash(false);
        }
        if !taken || data.is_empty() {
            self.tell(|t| (t.busy, t.message) = (None, "The photo failed, please try again".into()));
            return Ok(());
        }
        self.tell(|t| t.busy = Some("Saving"));
        let message = match save(&self.folder, &data, shot.turns) {
            Ok(path) => {
                self.tell(|t| t.saved += 1);
                match (dark, self.camera.flash_fault().filter(|_| flash)) {
                    (Some(why), _) => format!("No flash: {why}. Saved"),
                    (_, Some(FlashFault::TooHot)) => "Saved. The flash is too hot now".into(),
                    (_, Some(FlashFault::TooLong)) => "Saved. The flash ended too early".into(),
                    (_, Some(FlashFault::Other)) => "Saved. The flash has a fault".into(),
                    _ => format!("Saved, {} KB: {}", data.len().div_ceil(1024), path.file_stem().unwrap_or_default().to_string_lossy()),
                }
            }
            Err(e) => format!("Not saved: {e}"),
        };
        if let Some(i) = image::jpeg(&data, enough(self.size.1)) {
            // as in the viewfinder
            self.show(s, &i.fitted(self.size.0, self.size.1, SIDEWAYS as u8))?;
            s.review = Some(Instant::now() + REVIEW);
        }
        self.tell(|t| (t.busy, t.message) = (None, message));
        Ok(())
    }
}

/// How wide to decode a photo that is then made smaller for the display: with some to spare,
/// or it looks blurred.
fn enough(pixels: usize) -> usize {
    pixels * 3 / 2
}

/// The corners of the area the camera focuses on.
fn corners(i: &mut Image, color: u32) {
    let (w, h) = (i.w, i.h);
    if w < 40 || h < 40 {
        return;
    }
    let (x0, x1, y0, y1) = (w * 3 / 8, w * 5 / 8, h * 3 / 8, h * 5 / 8);
    for n in 0..10 {
        for t in 0..2 {
            for y in [y0 + t, y1 - t] {
                i.px[y * w + x0 + n] = color;
                i.px[y * w + x1 - n] = color;
            }
            for x in [x0 + t, x1 - t] {
                i.px[(y0 + n) * w + x] = color;
                i.px[(y1 - n) * w + x] = color;
            }
        }
    }
}

/// Into a new file named after the time; under another name until it is complete. `turns`: see
/// [`image::exif`].
fn save(folder: &Path, data: &[u8], turns: u8) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let stamp = stamp();
    let names = std::iter::once(stamp.clone()).chain((2..100).map(|n| format!("{stamp} {n}")));
    let path = names.map(|n| folder.join(n + ".jpg")).find(|p| !p.exists()).ok_or(io::ErrorKind::AlreadyExists)?;
    let part = path.with_extension("part");
    let written = OpenOptions::new().write(true).create(true).truncate(true).open(&part).and_then(|mut f| {
        // the time as "2026:12:31 19:05:12", and the photo without its first marker
        f.write_all(&image::exif(&stamp.replace(['-', '.'], ":"), turns))?;
        f.write_all(data.strip_prefix(b"\xff\xd8").unwrap_or(data))?;
        f.sync_all()
    });
    if let Err(e) = written.and_then(|()| fs::rename(&part, &path)) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flash_needs_battery() {
        assert_eq!([no_flash_at(Some(21)), no_flash_at(Some(100))], [None, None]);
        assert!([Some(20), Some(0), None].into_iter().all(|b| no_flash_at(b).is_some()));
    }

    #[test]
    fn photos_get_names_of_their_own() {
        let folder = std::env::temp_dir().join(format!("fbshell-camera-test-{}", std::process::id()));
        let paths: Vec<PathBuf> = (0..3).map(|n| save(&folder, &[0xff, 0xd8, n], 1).unwrap()).collect();
        for (n, p) in paths.iter().enumerate() {
            let d = fs::read(p).unwrap();
            assert_eq!((d.last(), image::turns(&d)), (Some(&(n as u8)), 1));
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 3);
        fs::remove_dir_all(&folder).unwrap();
    }
}

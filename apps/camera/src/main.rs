//! Camera: a viewfinder, photos as JPEG files in the card's `Photos` folder (or `~/Photos`),
//! and a look at them. Enter or the camera key takes a photo, the camera key half pressed only
//! focuses. The camera is off while the app is not on the display.

mod light;
mod worker;

use fbshell_sdk::device::camera::{Camera, BRIGHTNESS, WHITE_BALANCE, ZOOM};
use fbshell_sdk::device::storage;
use fbshell_sdk::picture::Picture;
use fbshell_sdk::ui::{fit, App, Event, Flow, Frame, Key, Rect};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use worker::{no_flash, Msg, Shot, State, Worker, SIDEWAYS};

/// The viewfinder in pixels and in fbshell's cells of 6x12, below the header
const FINDER: (usize, usize) = (180, 240);
const FINDER_CELLS: Rect = Rect::new(0, 1, 30, 20);
/// A photo in the list
const VIEW: (usize, usize) = (240, 204);
const VIEW_CELLS: Rect = Rect::new(0, 1, 40, 17);

/// The photos, newest first (their names are the time).
fn scan(folder: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path());
    let mut v: Vec<PathBuf> = files.filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg"))).collect();
    v.sort_by(|a, b| b.cmp(a));
    v
}

/// The largest zoom step for photos of a size. The zoom cuts out the middle of the sensor's
/// picture, and its range ends where that is as small as the smallest photo.
fn zoom_steps(sizes: &[(usize, usize)], size: (usize, usize), steps: i32) -> i32 {
    let (Some(large), Some(small)) = (sizes.first(), sizes.last()) else { return 0 };
    if small.0 >= large.0 {
        return steps;
    }
    let factor = |w: usize| large.0 as f64 / w as f64 - 1.0;
    ((factor(size.0) / factor(small.0) * steps as f64) as i32).clamp(0, steps)
}

fn megapixels(size: (usize, usize)) -> String {
    format!("{:.1} MP", (size.0 * size.1) as f32 / 1e6)
}

/// How many more photos fit, as "room for ...".
fn room(folder: &Path, size: (usize, usize)) -> String {
    // about what the P1i's camera makes of its best quality
    storage::free(folder).map_or(String::new(), |b| format!("room for {}", b / (size.0 * size.1 / 6) as u64))
}

enum Page {
    Viewfinder,
    Photos,
    Delete,
}

fn main() -> std::io::Result<()> {
    let folder = storage::folder("Photos");
    let camera = match Camera::find() {
        Ok(c) => c,
        Err(e) => {
            return App::new()?.run(|f: &mut Frame| {
                f.header("Camera");
                f.label(2, 4, "No camera that takes photos", f.theme().bad);
                f.label(2, 6, &fit(&e.to_string(), 36), f.theme().dim);
                Flow::Continue
            })
        }
    };
    let sizes = camera.photos.clone();
    let whites = camera.white_balances();
    let zoom_range = camera.range(ZOOM).map_or(0, |(_, max)| max);
    let bright_range = camera.range(BRIGHTNESS);
    let has_flash = camera.has_flash();
    let mut size = 0;
    let mut white = 0;
    // how the phone is held for the photos; it cannot tell
    let mut tall = true;
    let mut flash = false;
    let mut zoom = 0i64;
    let mut bright = 0i64;

    let mut app = App::new()?;
    let state = Arc::new(Mutex::new(State::default()));
    let (tx, rx) = channel();
    // the settings of whoever used the camera before
    for (id, there) in [(ZOOM, zoom_range > 0), (BRIGHTNESS, bright_range.is_some())] {
        if there {
            let _ = tx.send(Msg::Set(id, 0));
        }
    }
    if let Some((v, _)) = whites.first() {
        let _ = tx.send(Msg::Set(WHITE_BALANCE, *v));
    }
    let worker = Worker {
        camera,
        picture: Picture::new()?,
        state: state.clone(),
        waker: app.waker()?,
        folder: folder.clone(),
        at: (FINDER_CELLS.x, FINDER_CELLS.y),
        size: FINDER,
        view: VIEW,
        light: light::Light::new(),
    };
    let thread = std::thread::spawn(move || worker.run(rx));

    let mut photos = scan(&folder);
    let mut free = room(&folder, sizes[size]);
    let mut saved = 0;
    let mut page = Page::Viewfinder;
    let mut sel = 0;
    let send = |m: Msg| {
        let _ = tx.send(m);
    };

    let result = app.run(|f: &mut Frame| {
        if let Event::Shown(n) = f.event {
            send(Msg::Shown(n));
        }
        let t = f.theme();
        let (busy, message, failed) = {
            let s = state.lock().unwrap();
            if s.saved != saved {
                saved = s.saved;
                photos = scan(&folder);
                free = room(&folder, sizes[size]);
            }
            (s.busy, s.message.clone(), s.failed.clone())
        };
        let status = |f: &mut Frame, y: u16, otherwise: &str| match busy {
            Some(b) => f.label(1, y, &fit(b, 38), t.accent),
            None if !message.is_empty() => f.label(1, y, &fit(&message, 38), t.fg),
            None => f.label(1, y, &fit(otherwise, 38), t.dim),
        };

        let mut next = None;
        match page {
            Page::Viewfinder => {
                f.header("Camera");
                if let Some(why) = &failed {
                    f.label(2, 5, "The camera does not work now:", t.bad);
                    f.label(2, 7, &fit(why, 36), t.fg);
                    if f.button(Rect::new(1, 17, 38, 3), "Try again") {
                        send(Msg::Viewfinder);
                    }
                    return Flow::Continue;
                }
                // behind the picture, for as long as there is none
                f.label_centered(FINDER_CELLS, busy.unwrap_or("(only in fbshell)"), t.dim);
                let (mut focus, mut photo) = match f.event {
                    Event::Key(Key::F(11)) => (true, false),
                    Event::Key(Key::F(12)) => (false, true),
                    _ => (false, false),
                };
                // the first one has the focus: Enter takes a photo
                let mut rows = (1..).step_by(3);
                let mut button = || Rect::new(31, rows.next().unwrap_or(0), 9, 2);
                photo |= f.button(button(), "Photo");
                focus |= f.button(button(), "Focus");
                if photo {
                    send(Msg::Photo(Shot { size: sizes[size], turns: (SIDEWAYS && tall) as u8, flash }));
                } else if focus {
                    send(Msg::Focus(flash));
                }
                if has_flash && f.toggle(button(), if flash { "Flash on" } else { "Flash off" }, flash) {
                    let refused = if flash { None } else { no_flash() };
                    flash = !flash && refused.is_none();
                    state.lock().unwrap().message = refused.map_or(String::new(), |why| format!("No flash: {why}"));
                }
                if f.button(button(), "Photos") {
                    next = Some(Page::Photos);
                }
                if f.button(button(), if tall { "Tall" } else { "Wide" }) {
                    tall = !tall;
                }
                if f.button(button(), &format!("{}x{}", sizes[size].0, sizes[size].1)) {
                    size = (size + 1) % sizes.len();
                    free = room(&folder, sizes[size]);
                    let max = zoom_steps(&sizes, sizes[size], zoom_range) as i64;
                    if zoom > max {
                        zoom = max;
                        send(Msg::Set(ZOOM, zoom as i32));
                    }
                }
                if let Some((_, name)) = whites.get(white) {
                    if f.button(button(), if white == 0 { "WB Auto" } else { name }) {
                        white = (white + 1) % whites.len();
                        send(Msg::Set(WHITE_BALANCE, whites[white].0));
                    }
                }

                let max = zoom_steps(&sizes, sizes[size], zoom_range) as i64;
                if zoom_range > 0 {
                    if max == 0 {
                        f.label(1, 21, &format!("No zoom at {}", megapixels(sizes[size])), t.dim);
                    } else {
                        f.label(1, 21, "Zoom", t.dim);
                        if f.slider(Rect::new(6, 21, 13, 1), &mut zoom, 0, max) {
                            send(Msg::Set(ZOOM, zoom as i32));
                        }
                    }
                }
                if let Some((min, max)) = bright_range {
                    f.label(20, 21, "Bright", t.dim);
                    if f.slider(Rect::new(27, 21, 13, 1), &mut bright, min as i64, max as i64) {
                        send(Msg::Set(BRIGHTNESS, bright as i32));
                    }
                }
                let hold = if tall { "phone upright" } else { "camera key on top" };
                status(f, 22, &format!("{free}, {hold}"));
            }
            Page::Photos => {
                let count = photos.len();
                f.header_with("Photos", "Back: camera");
                let before = sel;
                match f.event {
                    Event::Key(Key::Left) => sel = (sel + 1).min(count.saturating_sub(1)),
                    Event::Key(Key::Right) => sel = sel.saturating_sub(1),
                    _ => {}
                }
                if matches!(f.event, Event::Key(Key::Left | Key::Right)) {
                    f.event = Event::None;
                }
                let b = Rect::new(1, 19, 38, 2).columns(3, 1);
                if f.button(b[0], "< Older") {
                    sel = (sel + 1).min(count.saturating_sub(1));
                }
                if f.button(b[1], "Newer >") {
                    sel = sel.saturating_sub(1);
                }
                if f.button(b[2], "Delete") && count > 0 && busy.is_none() {
                    next = Some(Page::Delete);
                }
                let camera = f.button(Rect::new(1, 22, 38, 1), "Camera");
                if camera || f.back() || matches!(f.event, Event::Key(Key::F(_))) {
                    next = Some(Page::Viewfinder);
                } else if count == 0 {
                    f.label_centered(VIEW_CELLS, "No photos yet", t.fg);
                } else {
                    if sel != before {
                        send(Msg::View(photos[sel].clone()));
                    }
                    let name = photos[sel].file_stem().unwrap_or_default().to_string_lossy();
                    status(f, 18, &format!("{name}   {} of {count}", sel + 1));
                }
            }
            Page::Delete => {
                f.header_with("Photos", "Back: keep");
                f.label(1, 18, "Delete this photo?", t.fg);
                let b = Rect::new(1, 20, 38, 2).columns(2, 2);
                if f.button(b[0], "Keep") || f.back() {
                    next = Some(Page::Photos);
                }
                if f.button(b[1], "Delete") {
                    let result = fs::remove_file(&photos[sel]);
                    photos = scan(&folder);
                    free = room(&folder, sizes[size]);
                    sel = sel.min(photos.len().saturating_sub(1));
                    next = Some(Page::Photos);
                    if let Err(e) = result {
                        state.lock().unwrap().message = format!("Not deleted: {e}");
                    }
                }
            }
        }
        if let Some(p) = next {
            match p {
                Page::Viewfinder => {
                    sel = 0;
                    send(Msg::Viewfinder);
                }
                Page::Photos => match photos.get(sel) {
                    Some(p) => send(Msg::View(p.clone())),
                    None => send(Msg::Empty),
                },
                Page::Delete => {}
            }
            page = p;
            f.set_focus(0);
        }
        Flow::Continue
    });
    let _ = tx.send(Msg::Quit);
    let _ = thread.join();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom() {
        let sizes = [(2048, 1536), (1600, 1200), (1280, 960), (1152, 864), (1024, 768), (800, 600), (640, 480)];
        // what the P1i's camera allows for each
        for (size, allowed) in sizes.iter().zip([0, 2, 6, 7, 10, 15, 21]) {
            let z = zoom_steps(&sizes, *size, 21);
            assert!(z <= allowed && z >= allowed - 1, "{size:?}: {z}");
        }
        assert_eq!(zoom_steps(&sizes[..1], sizes[0], 21), 21);
    }
}

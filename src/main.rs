//! fbshell -- a small text UI for phones running Linux: a status bar (clock, connectivity,
//! battery) above a launcher, whose entries run in a terminal view under the bar, with a row
//! of soft keys below it. A tap on the status bar (or Home) goes back to the launcher and
//! leaves the program running; choosing its entry again resumes it.
//!
//! Runs on a virtual console (e.g. from getty instead of a shell, or `openvt -s -w fbshell`):
//! it switches the console to graphics mode, draws on the framebuffer itself and reads keys
//! from the console, so anything that types into it works (a keyboard, or a daemon that maps
//! a phone keypad).
//!
//! It also switches the display: off with the power key or after `--timeout` seconds without
//! input (0: never), on again with the power key or any key, behind a lock screen.
//!
//!   fbshell [--fb /dev/fb0] [--timeout 60]

mod canvas;
mod display;
mod fb;
mod keyboard;
mod launcher;
mod lockscreen;
mod picture;
mod softkeys;
mod status;
mod symbols;
mod term;
mod touch;
mod volume;

use canvas::Canvas;
use display::{Backlight, InputWatch, Owner, PowerKey};
use fb::Framebuffer;
use keyboard::Keyboard;
use launcher::{Action, Launcher};
use lockscreen::LockScreen;
use softkeys::{SoftKey, SoftKeys, KEYS_H};
use status::{Status, BAR_H};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use symbols::{Pick, Symbols};
use term::{Session, CELL_H, CELL_W};
use touch::{Touch, Touchscreen};
use volume::VolumeKeys;

const KDSETMODE: libc::c_ulong = 0x4b3a;
const KD_TEXT: libc::c_int = 0;
const KD_GRAPHICS: libc::c_int = 1;
const VT_GETSTATE: libc::c_ulong = 0x5603;

#[repr(C)]
#[derive(Default)]
struct VtStat {
    v_active: u16,
    v_signal: u16,
    v_state: u16,
}

/// Whether input ends inside an escape sequence (its rest still to come).
fn incomplete_escape(input: &[u8]) -> bool {
    let Some(esc) = input.iter().rposition(|&b| b == 0x1b) else { return false };
    match &input[esc + 1..] {
        [] | [b'['] | [b'O'] => true,
        [b'[', rest @ ..] => !rest.iter().any(|b| b.is_ascii_alphabetic() || *b == b'~'),
        _ => false,
    }
}

/// Input without the camera key (typed as F11 half and F12 fully pressed): only for the program
/// on screen. In a pocket it must not wake the display, and the launcher would see the digits.
fn without_camera_key(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut rest = input;
    while let Some(&b) = rest.first() {
        let n = if rest.starts_with(b"\x1b[23~") || rest.starts_with(b"\x1b[24~") { 5 } else { 1 };
        if n == 1 {
            out.push(b);
        }
        rest = &rest[n..];
    }
    out
}

/// The virtual console number of stdin, if it is one.
fn our_vt() -> Option<u16> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(0, &mut st) } < 0 {
        return None;
    }
    let (major, minor) = (libc::major(st.st_rdev), libc::minor(st.st_rdev));
    (major == 4 && (1..64).contains(&minor)).then_some(minor as u16)
}

/// Whether our console is the one on the display (touches belong to it then).
fn in_front(vt: Option<u16>) -> bool {
    let Some(vt) = vt else { return true };
    let mut vs = VtStat::default();
    let r = unsafe { libc::ioctl(0, VT_GETSTATE as _, &mut vs) };
    r < 0 || vs.v_active == vt
}

const STATUS_EVERY: Duration = Duration::from_secs(2);
const FRAME_MIN: Duration = Duration::from_millis(40);
/// The lock screen goes dark again after this without input
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

static QUIT: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    QUIT.store(true, Ordering::Relaxed);
}

/// The console on stdin: raw input and graphics mode (no kernel text drawn over us) while
/// fbshell runs, restored when dropped.
struct Console {
    saved: Option<libc::termios>,
    graphics: bool,
}

impl Console {
    fn take() -> Console {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        let saved = if unsafe { libc::tcgetattr(0, &mut t) } == 0 {
            let saved = t;
            unsafe {
                libc::cfmakeraw(&mut t);
                libc::tcsetattr(0, libc::TCSANOW, &t);
            }
            Some(saved)
        } else {
            None
        };
        let graphics = unsafe { libc::ioctl(0, KDSETMODE as _, KD_GRAPHICS) } == 0;
        Console { saved, graphics }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        unsafe {
            if self.graphics {
                libc::ioctl(0, KDSETMODE as _, KD_TEXT);
            }
            if let Some(t) = &self.saved {
                libc::tcsetattr(0, libc::TCSANOW, t);
            }
        }
    }
}

/// A program started from the launcher.
struct Running {
    entry: usize,
    session: Session,
}

/// What a finger that is down started on.
#[derive(Clone, Copy)]
enum Grab {
    Bar,
    Key(SoftKey),
    /// a drag in the terminal: where it started and the scrollback then
    Scroll { y: i32, from: usize },
    /// touches reported to the program as mouse events
    Mouse,
    Symbols,
    Launcher,
}

struct App {
    fb: Framebuffer,
    canvas: Canvas,
    status: Status,
    launcher: Launcher,
    keys: SoftKeys,
    symbols: Symbols,
    running: Vec<Running>,
    /// index into `running` of the program on screen; None: the launcher
    view: Option<usize>,
    grab: Option<Grab>,
    rows: u16,
    cols: u16,
    quit: bool,
    backlight: Option<Backlight>,
    /// the display is on (as far as fbshell knows)
    on: bool,
    locked: bool,
    lock: LockScreen,
    keyboard: Keyboard,
    volume: VolumeKeys,
}

impl App {
    /// Show an entry's program, starting it unless it is still running.
    fn choose(&mut self, entry: usize) {
        self.symbols.open = false;
        if let Some(i) = self.running.iter().position(|r| r.entry == entry) {
            self.view = Some(i);
            return;
        }
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        let argv: Vec<String> = match self.launcher.entries[entry].action.clone() {
            Action::Exit => {
                self.quit = true;
                return;
            }
            Action::Terminal => vec![shell, "-l".to_string()],
            Action::Command(cmd) => vec!["/bin/sh".to_string(), "-c".to_string(), cmd],
        };
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        match Session::spawn(&argv, self.rows, self.cols) {
            Ok(session) => {
                self.running.push(Running { entry, session });
                self.view = Some(self.running.len() - 1);
            }
            Err(e) => eprintln!("fbshell: {}: {e}", argv[0]),
        }
    }

    fn session(&mut self) -> Option<&mut Session> {
        self.view.map(|i| &mut self.running[i].session)
    }

    fn symbols_open(&self) -> bool {
        self.view.is_some() && self.symbols.open
    }

    /// What came of a touch or key in the table of special characters.
    fn picked(&mut self, pick: Pick) {
        self.symbols.open = pick == Pick::Open;
        if let Pick::Char(ch) = pick {
            self.typed(&[ch]);
        }
    }

    /// Typed input for the table of special characters if it is open, for the program on
    /// screen (Ctrl latch, cursor key mode, back to the live screen) or the launcher.
    fn typed(&mut self, input: &[u8]) {
        if self.symbols_open() {
            let pick = self.symbols.input(input);
            if pick != Pick::Pass {
                self.picked(pick);
                return;
            }
            self.symbols.open = false;
        }
        let ctrl = std::mem::take(&mut self.keys.ctrl);
        let typed = if ctrl || self.view.is_none() { Vec::new() } else { self.keyboard.typed(input) };
        let Some(s) = self.session() else {
            if let Some(entry) = self.launcher.input(input) {
                self.choose(entry);
            }
            return;
        };
        let mut bytes = if ctrl { softkeys::ctrl(input) } else { typed };
        if s.app_cursor() {
            bytes = softkeys::app_cursor_keys(&bytes);
        }
        s.set_scrollback(0);
        s.send(&bytes);
    }

    fn switch_language(&mut self) {
        self.symbols.open = false;
        self.keyboard.switch();
    }

    fn soft_key(&mut self, key: SoftKey) {
        self.keyboard.help = false;
        match key {
            SoftKey::Home => self.view = None,
            SoftKey::Ctrl => self.keys.ctrl = !self.keys.ctrl,
            SoftKey::Sym => self.symbols.toggle(),
            SoftKey::Language(_) => self.switch_language(),
            _ => {
                if let Some(s) = self.session() {
                    let bytes = SoftKeys::bytes(key, s.app_cursor());
                    s.set_scrollback(0);
                    s.send(bytes);
                }
            }
        }
    }

    fn touch(&mut self, t: Touch) {
        if matches!(t, Touch::Down(..)) && self.keyboard.help && self.keys.key_at(0, t.y()).is_none() {
            // a tap closes the picture of the keys, and does nothing else
            self.keyboard.help = false;
            self.grab = None;
            return;
        }
        let (x, y) = match t {
            Touch::Down(x, y) | Touch::Move(x, y) | Touch::Up(x, y) => (x, y),
        };
        if let Touch::Down(..) = t {
            self.grab = Some(if y < BAR_H as i32 {
                Grab::Bar
            } else if self.view.is_none() {
                Grab::Launcher
            } else if let Some(k) = self.keys.key_at(x, y) {
                Grab::Key(k)
            } else if self.symbols_open() {
                Grab::Symbols
            } else if self.session().map_or(false, |s| s.wants_mouse()) {
                Grab::Mouse
            } else {
                let from = self.session().map_or(0, |s| s.scrollback());
                Grab::Scroll { y, from }
            });
        }
        let Some(grab) = self.grab else { return };
        let up = matches!(t, Touch::Up(..));
        match grab {
            Grab::Bar => {
                if up && y < BAR_H as i32 {
                    self.view = None;
                }
            }
            Grab::Launcher => {
                if let Some(entry) = self.launcher.touch(t) {
                    self.choose(entry);
                }
            }
            Grab::Key(k) => {
                let on_key = self.keys.key_at(x, y) == Some(k);
                self.keys.pressed = (on_key && !up).then_some(k);
                if up && on_key {
                    self.soft_key(k);
                }
            }
            Grab::Symbols => {
                let pick = self.symbols.touch(t);
                self.picked(pick);
            }
            Grab::Mouse => {
                let kind = match t {
                    Touch::Down(..) => 0,
                    Touch::Move(..) => 1,
                    Touch::Up(..) => 2,
                };
                let col = (x / CELL_W as i32).max(0) as u16;
                let row = ((y - BAR_H as i32) / CELL_H as i32).max(0) as u16;
                if let Some(s) = self.session() {
                    s.mouse(kind, col, row);
                }
            }
            Grab::Scroll { y: y0, from } => {
                // dragging down shows older lines
                let lines = (from as i32 + (y - y0) / CELL_H as i32).max(0) as usize;
                if let Some(s) = self.session() {
                    s.set_scrollback(lines);
                }
            }
        }
        if up {
            self.grab = None;
            self.keys.pressed = None;
        }
    }

    /// Take the programs' output; drop those that have exited.
    fn pump(&mut self, ready: &[bool]) {
        let mut i = 0;
        for &r in ready {
            if r && !self.running[i].session.pump() {
                self.running.remove(i);
                self.view = match self.view {
                    Some(v) if v == i => None,
                    Some(v) if v > i => Some(v - 1),
                    v => v,
                };
                continue;
            }
            i += 1;
        }
    }

    /// Display off; it comes back locked. A panel with its own frame memory (the P1i's) keeps
    /// showing the last frame, readable in daylight without the backlight: black first, and
    /// time for it to reach the panel before the display controller is held.
    fn screen_off(&mut self) {
        if let Some(b) = &self.backlight {
            let h = self.canvas.h;
            self.canvas.fill(0, 0, self.canvas.w as i32, h as i32, 0);
            self.fb.present(&self.canvas, 0, h);
            std::thread::sleep(Duration::from_millis(100));
            b.set(false);
        }
        self.on = false;
        self.locked = true;
        self.grab = None;
        self.keys.pressed = None;
    }

    /// Display on, with the lock screen drawn first so the old screen does not flash up.
    fn screen_on(&mut self) {
        self.status = Status::read();
        self.lock.reset();
        self.on = true;
        self.draw(false);
        if let Some(b) = &self.backlight {
            b.set(true);
        }
    }

    fn draw(&mut self, bar_only: bool) {
        if self.locked {
            self.lock.draw(&mut self.canvas, &self.status);
            self.volume.draw(&mut self.canvas);
            let h = self.canvas.h;
            self.fb.present(&self.canvas, 0, h);
            return;
        }
        self.status.draw(&mut self.canvas);
        self.volume.draw(&mut self.canvas);
        if bar_only {
            self.fb.present(&self.canvas, 0, BAR_H);
            return;
        }
        match self.view {
            Some(i) => {
                let top = self.keys.top();
                self.canvas.fill(0, BAR_H as i32, self.canvas.w as i32, top - BAR_H as i32, 0);
                self.running[i].session.draw(&mut self.canvas, BAR_H as i32);
                self.picture();
                if self.symbols.open {
                    self.symbols.draw(&mut self.canvas);
                }
                if self.keyboard.help {
                    self.keyboard.draw(&mut self.canvas, top);
                }
                self.keys.sym = self.symbols.open;
                self.keys.language = self.keyboard.label();
                self.keys.draw(&mut self.canvas);
            }
            None => {
                let running: Vec<usize> = self.running.iter().map(|r| r.entry).collect();
                self.launcher.draw(&mut self.canvas, BAR_H as i32, &running);
            }
        }
        let h = self.canvas.h;
        self.fb.present(&self.canvas, 0, h);
        self.answer();
    }

    /// Put the program's picture on the canvas; the rows it covers.
    fn picture(&mut self) -> (usize, usize) {
        let bottom = self.keys.top() as usize;
        let picture = self.view.and_then(|i| self.running[i].session.picture.as_ref());
        picture.map_or((0, 0), |p| p.draw(&mut self.canvas, BAR_H, bottom, (CELL_W, CELL_H)))
    }

    /// Tell the program that its picture is on the display.
    fn answer(&mut self) {
        if let Some(s) = self.session() {
            if let Some(a) = s.picture.as_mut().and_then(picture::Picture::answer) {
                s.send(a.as_bytes());
            }
        }
    }

    /// Only the picture is new: a viewfinder's next frame.
    fn draw_picture(&mut self) {
        let (y0, y1) = self.picture();
        self.fb.present(&self.canvas, y0, y1);
        self.answer();
    }
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let fb_path = match args.iter().position(|a| a == "--fb") {
        Some(i) => args.get(i + 1).cloned().unwrap_or_default(),
        None => "/dev/fb0".to_string(),
    };
    let timeout = match args.iter().position(|a| a == "--timeout") {
        Some(i) => args.get(i + 1).and_then(|t| t.parse().ok()).unwrap_or(60),
        None => 60,
    };
    let timeout = (timeout > 0).then(|| Duration::from_secs(timeout));
    let fb = Framebuffer::open(&fb_path).map_err(|e| {
        eprintln!("fbshell: {fb_path}: {e}");
        e
    })?;
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        unsafe { libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }

    // without a locale, shells would delete half a letter of most languages; before any thread
    if ["LC_ALL", "LC_CTYPE", "LANG"].iter().all(|v| std::env::var_os(v).is_none_or(|v| v.is_empty())) {
        std::env::set_var("LC_CTYPE", "C.UTF-8");
    }

    let (w, h) = (fb.width, fb.height);
    let keys = SoftKeys::new(w, h);
    let mut app = App {
        fb,
        canvas: Canvas::new(w, h),
        status: Status::read(),
        launcher: Launcher::new(launcher::load()),
        symbols: Symbols::new(w, keys.top()),
        keys,
        running: Vec::new(),
        view: None,
        grab: None,
        rows: ((h - BAR_H - KEYS_H) / CELL_H) as u16,
        cols: (w / CELL_W) as u16,
        quit: false,
        backlight: Backlight::find(),
        on: true,
        locked: false,
        lock: LockScreen::default(),
        keyboard: Keyboard::load(),
        volume: VolumeKeys::start()?,
    };
    let console = Console::take();
    let vt = our_vt();
    let mut touch = Touchscreen::open(w, h);
    if let Some(b) = &app.backlight {
        b.set(true);
    }
    // the power key is ours only with the pid file that tells p1ibat so (else it switches
    // the display itself, and fbshell follows the backlight)
    let owner = app.backlight.as_ref().and_then(|_| Owner::claim());
    let mut power = owner.as_ref().and_then(|_| PowerKey::open());
    let watch = owner.as_ref().and_then(|_| InputWatch::new());
    let mut last_input = Instant::now();

    let mut next_status = Instant::now() + STATUS_EVERY;
    let mut last_frame = Instant::now() - FRAME_MIN;
    let mut dirty = true;
    let mut buf = [0u8; 1024];
    while !QUIT.load(Ordering::Relaxed) && !app.quit {
        let now = Instant::now();
        // the display goes off after a while without input (sooner on the lock screen)
        let idle = if app.locked { Some(LOCK_TIMEOUT) } else { timeout };
        let off_at = idle.filter(|_| app.on && app.backlight.is_some()).map(|d| last_input + d);
        if off_at.map_or(false, |t| now >= t) {
            app.screen_off();
        }
        if app.on && dirty && now >= last_frame + FRAME_MIN {
            app.draw(false);
            dirty = false;
            last_frame = now;
        }
        // with the display off nothing is drawn or polled: asleep until input (unless the
        // backlight is someone else's, to follow)
        let timeout = if app.on || owner.is_none() {
            let mut wake = next_status;
            if app.on && dirty {
                wake = wake.min(last_frame + FRAME_MIN);
            }
            for t in [off_at, app.volume.until()].into_iter().flatten() {
                wake = wake.min(t);
            }
            wake.saturating_duration_since(Instant::now()).as_millis() as i32
        } else {
            -1
        };

        // stdin, the touchscreen, the power key, new input devices (-1: ignored by poll), the
        // thread for the volume, the programs
        let mut fds = vec![
            libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: touch.as_ref().map_or(-1, Touchscreen::fd), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: power.as_ref().map_or(-1, PowerKey::fd), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: watch.as_ref().map_or(-1, InputWatch::fd), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: app.volume.fd(), events: libc::POLLIN, revents: 0 },
        ];
        for r in &app.running {
            fds.push(libc::pollfd { fd: r.session.fd(), events: libc::POLLIN, revents: 0 });
        }
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            continue; // EINTR (a signal)
        }

        let new_volume = fds[4].revents != 0;
        if new_volume {
            app.volume.changed();
        }
        if (new_volume | app.volume.expire()) && app.on && !dirty {
            app.draw(true);
        }

        if fds[3].revents != 0 {
            if let Some(w) = &watch {
                w.drain();
            }
            if power.is_none() {
                power = PowerKey::open();
            }
        }
        if fds[2].revents != 0 {
            match power.as_mut().map(PowerKey::read) {
                Some(Some(true)) => {
                    if app.on {
                        app.screen_off();
                    } else {
                        app.screen_on();
                        last_input = Instant::now();
                    }
                }
                Some(Some(false)) => {}
                _ => power = PowerKey::open(), // gone: p1ibat restarted
            }
        }

        let ready: Vec<bool> = fds[5..].iter().map(|f| f.revents != 0).collect();
        if ready.iter().any(|&r| r) {
            let before = app.running.len();
            app.pump(&ready);
            // only output on screen (or a program gone) needs a redraw
            dirty |= app.running.len() != before;
            let covered = app.symbols_open() || app.keyboard.help;
            if let Some(s) = app.session() {
                dirty |= std::mem::take(&mut s.changed);
                if s.picture.as_ref().is_some_and(picture::Picture::waiting) {
                    if covered {
                        dirty = true;
                    } else if app.on && !app.locked && !dirty {
                        app.draw_picture();
                    }
                }
            }
        }
        if fds[1].revents != 0 {
            let touches = touch.as_mut().map(Touchscreen::read).unwrap_or_default();
            // touches neither wake the display nor unlock it (a phone in a pocket)
            if app.on && !app.locked && in_front(vt) && !touches.is_empty() {
                for t in touches {
                    app.touch(t);
                }
                last_input = Instant::now();
                dirty = true;
            }
        }
        if fds[0].revents & libc::POLLIN != 0 {
            let mut input = Vec::new();
            loop {
                let n = unsafe { libc::read(0, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n <= 0 {
                    break;
                }
                input.extend_from_slice(&buf[..n as usize]);
                // a keypad daemon types an escape sequence one character at a time
                let mut more = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
                if !incomplete_escape(&input) || unsafe { libc::poll(&mut more, 1, 50) } <= 0 {
                    break;
                }
            }
            // also in the dark and on the lock screen, and without waking the display
            let (rest, steps) = volume::take(&input);
            input = rest;
            if steps != 0 {
                app.volume.change(steps);
                last_input = Instant::now();
            }
            if app.on && !app.locked && !input.is_empty() {
                app.keyboard.help = false;
            }
            while let Some(i) = input.windows(keyboard::NEXT.len()).position(|w| w == keyboard::NEXT) {
                input.drain(i..i + keyboard::NEXT.len());
                if app.on && !app.locked {
                    app.switch_language();
                    last_input = Instant::now();
                    dirty = true;
                }
            }
            if !app.on || app.locked || app.view.is_none() {
                input = without_camera_key(&input);
            }
            if !input.is_empty() {
                if !app.on {
                    // any key wakes the display, onto the lock screen; the key goes no further
                    app.screen_on();
                } else if app.locked {
                    if app.lock.input(&input) {
                        app.locked = false;
                    }
                } else {
                    app.typed(&input);
                }
                last_input = Instant::now();
                dirty = true;
            }
        } else if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            break; // the console went away
        }

        if Instant::now() >= next_status {
            // switched by someone else (p1ibat without our pid file, an app)?
            let lit = app.backlight.as_ref().map_or(true, Backlight::is_on);
            if lit != app.on {
                if lit {
                    app.locked = owner.is_some() || app.locked;
                    app.on = true;
                    app.lock.reset();
                    last_input = Instant::now();
                    dirty = true;
                } else {
                    app.on = false;
                    app.locked = true;
                }
            }
            if app.on {
                let s = Status::read();
                if app.locked {
                    // the clock, and the hint going back after a single *
                    app.status = s;
                    dirty = true;
                } else if s != app.status {
                    app.status = s;
                    if !dirty {
                        app.draw(true);
                    }
                }
            }
            next_status = Instant::now() + STATUS_EVERY;
        }
    }

    app.running.clear();
    if let Some(b) = &app.backlight {
        b.set(true); // for the console that follows
    }
    drop(owner);
    // leave a black screen for the console to redraw on
    app.canvas.fill(0, 0, w as i32, h as i32, 0);
    app.fb.present(&app.canvas, 0, h);
    drop(console);
    Ok(())
}

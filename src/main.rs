//! fbshell -- a small text UI for phones running Linux: a status bar (clock, connectivity,
//! battery) above a launcher, whose entries run in a terminal view under the bar.
//!
//! Runs on a virtual console (e.g. from getty instead of a shell, or `openvt -s -w fbshell`):
//! it switches the console to graphics mode, draws on the framebuffer itself and reads keys
//! from the console, so anything that types into it works (a keyboard, or a daemon that maps
//! a phone keypad).
//!
//!   fbshell [--fb /dev/fb0]

mod canvas;
mod fb;
mod launcher;
mod status;
mod term;
mod touch;

use canvas::Canvas;
use fb::Framebuffer;
use launcher::{Action, Launcher};
use status::{Status, BAR_H};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use term::{Session, CELL_H, CELL_W};
use touch::Touchscreen;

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

struct App {
    fb: Framebuffer,
    canvas: Canvas,
    status: Status,
    launcher: Launcher,
    session: Option<Session>,
    rows: u16,
    cols: u16,
}

impl App {
    fn start(&mut self, action: Action) -> bool {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        let argv: Vec<String> = match action {
            Action::Exit => return false,
            Action::Terminal => vec![shell, "-l".to_string()],
            Action::Command(cmd) => vec!["/bin/sh".to_string(), "-c".to_string(), cmd],
        };
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        match Session::spawn(&argv, self.rows, self.cols) {
            Ok(s) => self.session = Some(s),
            Err(e) => eprintln!("fbshell: {}: {e}", argv[0]),
        }
        true
    }

    fn draw(&mut self, bar_only: bool) {
        self.status.draw(&mut self.canvas);
        if bar_only {
            self.fb.present(&self.canvas, 0, BAR_H);
            return;
        }
        match &self.session {
            Some(s) => s.draw(&mut self.canvas, BAR_H as i32),
            None => self.launcher.draw(&mut self.canvas, BAR_H as i32),
        }
        let h = self.canvas.h;
        self.fb.present(&self.canvas, 0, h);
    }
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let fb_path = match args.iter().position(|a| a == "--fb") {
        Some(i) => args.get(i + 1).cloned().unwrap_or_default(),
        None => "/dev/fb0".to_string(),
    };
    let fb = Framebuffer::open(&fb_path).map_err(|e| {
        eprintln!("fbshell: {fb_path}: {e}");
        e
    })?;
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        unsafe { libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }

    let (w, h) = (fb.width, fb.height);
    let mut app = App {
        fb,
        canvas: Canvas::new(w, h),
        status: Status::read(),
        launcher: Launcher::new(launcher::load()),
        session: None,
        rows: ((h - BAR_H) / CELL_H) as u16,
        cols: (w / CELL_W) as u16,
    };
    let console = Console::take();
    let vt = our_vt();
    let mut touch = Touchscreen::open(w, h);

    let mut next_status = Instant::now() + STATUS_EVERY;
    let mut last_frame = Instant::now() - FRAME_MIN;
    let mut dirty = true;
    let mut buf = [0u8; 1024];
    while !QUIT.load(Ordering::Relaxed) {
        let now = Instant::now();
        if dirty && now >= last_frame + FRAME_MIN {
            app.draw(false);
            dirty = false;
            last_frame = now;
        }
        let mut wake = next_status;
        if dirty {
            wake = wake.min(last_frame + FRAME_MIN);
        }
        let timeout = wake.saturating_duration_since(Instant::now()).as_millis() as i32;

        // stdin, the touchscreen (or -1: ignored by poll), the session
        let mut fds = vec![
            libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: touch.as_ref().map_or(-1, Touchscreen::fd), events: libc::POLLIN, revents: 0 },
        ];
        if let Some(s) = &app.session {
            fds.push(libc::pollfd { fd: s.fd(), events: libc::POLLIN, revents: 0 });
        }
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            continue; // EINTR (a signal)
        }

        if fds[1].revents != 0 {
            let touches = touch.as_mut().map(Touchscreen::read).unwrap_or_default();
            if app.session.is_none() && in_front(vt) {
                for t in touches {
                    if let Some(action) = app.launcher.touch(t) {
                        if !app.start(action) {
                            QUIT.store(true, Ordering::Relaxed);
                        }
                        break;
                    }
                }
                dirty = true;
            }
        }
        if fds.len() > 2 && fds[2].revents != 0 {
            let alive = app.session.as_mut().map_or(false, Session::pump);
            if !alive {
                app.session = None;
            }
            dirty = true;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            let n = unsafe { libc::read(0, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                let input = &buf[..n as usize];
                match &mut app.session {
                    Some(s) => s.send(input),
                    None => {
                        if let Some(action) = app.launcher.input(input) {
                            if !app.start(action) {
                                break;
                            }
                        }
                        dirty = true;
                    }
                }
            }
        } else if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            break; // the console went away
        }

        if Instant::now() >= next_status {
            let s = Status::read();
            if s != app.status {
                app.status = s;
                if !dirty {
                    app.draw(true);
                }
            }
            next_status = Instant::now() + STATUS_EVERY;
        }
    }

    app.session = None;
    // leave a black screen for the console to redraw on
    app.canvas.fill(0, 0, w as i32, h as i32, 0);
    app.fb.present(&app.canvas, 0, h);
    drop(console);
    Ok(())
}

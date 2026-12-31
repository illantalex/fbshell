//! Phone-style UI for terminal apps: a cell buffer drawn with as little output as possible,
//! input (keys and touches as xterm mouse events) and immediate-mode widgets.
//!
//! ```no_run
//! use fbshell_sdk::ui::{App, Flow, Rect};
//! let mut count = 0;
//! App::new().unwrap().run(|f| {
//!     f.header("Counter");
//!     f.label(2, 3, &format!("Pressed {count} times"), f.theme().fg);
//!     if f.button(Rect::new(2, 6, 36, 3), "Press me") {
//!         count += 1;
//!     }
//!     Flow::Continue
//! }).unwrap();
//! ```
//!
//! Each frame the closure draws the whole screen and gets the current [`Event`]; widgets
//! return what the user did with them. Arrow keys move the focus between widgets (sliders
//! take Left/Right, lists Up/Down), Enter activates the focused one, touches act on the
//! widget under the finger. Back (Ctrl-C) or Esc that no widget used ends `run`.

use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type Color = u32;

/// Colours, the same as fbshell's own.
#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Color,
    pub fg: Color,
    pub dim: Color,
    pub panel: Color,
    pub header: Color,
    pub accent: Color,
    pub pressed: Color,
    pub good: Color,
    pub bad: Color,
}

pub const THEME: Theme = Theme {
    bg: 0x101418,
    fg: 0xe8e8e8,
    dim: 0x6c7380,
    panel: 0x2b3444,
    header: 0x1c2330,
    accent: 0x2f6fbf,
    pressed: 0x5a96e0,
    good: 0x58c46a,
    bad: 0xe05050,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// `n` equal parts side by side, `gap` columns apart.
    pub fn columns(&self, n: u16, gap: u16) -> Vec<Rect> {
        let w = (self.w.saturating_sub(gap * (n - 1))) / n;
        (0..n).map(|i| Rect::new(self.x + i * (w + gap), self.y, w, self.h)).collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Esc,
    Up,
    Down,
    Left,
    Right,
    /// Ctrl-C: the phone's Back key
    Back,
    Ctrl(char),
    /// F11 and F12: a camera key half and fully pressed (the P1i's)
    F(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TouchKind {
    Down,
    Drag,
    Up,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// a redraw without input (the first frame, or after a focus change)
    None,
    /// the tick interval passed (see [`App::tick`]), or a [`Waker`] was used
    Tick,
    Key(Key),
    /// a touch at a cell (column, row)
    Touch(TouchKind, u16, u16),
    /// a [`Picture`](crate::picture::Picture) with this number is on the display
    Shown(u32),
}

pub enum Flow {
    Continue,
    Quit,
}

#[derive(Clone, Copy, PartialEq)]
struct Cell {
    ch: char,
    fg: Color,
    bg: Color,
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// The terminal: raw mode, alternate screen, no cursor, touch reporting; restored on drop.
struct Term {
    saved: Option<libc::termios>,
    w: u16,
    h: u16,
}

impl Term {
    fn new() -> io::Result<Term> {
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
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        unsafe { libc::ioctl(1, libc::TIOCGWINSZ as _, &mut ws) };
        let (w, h) = if ws.ws_col > 0 { (ws.ws_col, ws.ws_row) } else { (40, 23) };
        // alternate screen, cursor off, button press/drag reporting, SGR coordinates
        io::stdout().write_all(b"\x1b[?1049h\x1b[?25l\x1b[?1002h\x1b[?1006h")?;
        io::stdout().flush()?;
        for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            unsafe { libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        }
        Ok(Term { saved, w, h })
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = io::stdout().write_all(b"\x1b[?1002l\x1b[?1006l\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
        if let Some(t) = &self.saved {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
        }
    }
}

/// Whether input ends inside an escape sequence (keypad daemons type one character at a
/// time, so a sequence can arrive in pieces).
pub(crate) fn incomplete(input: &[u8]) -> bool {
    let Some(esc) = input.iter().rposition(|&b| b == 0x1b) else { return false };
    let tail = &input[esc + 1..];
    match tail {
        [] | [b'['] | [b'O'] => true,
        [b'[', rest @ ..] => !rest.iter().any(|b| b.is_ascii_alphabetic() || *b == b'~'),
        _ => false,
    }
}

/// Keys and touches in a chunk of terminal input.
fn parse(input: &[u8], out: &mut Vec<Event>) {
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        i += 1;
        let key = match b {
            0x1b => {
                if i + 1 < input.len() && (input[i] == b'[' || input[i] == b'O') {
                    if input[i] == b'[' && input[i + 1] == b'<' {
                        // SGR mouse: ESC [ < b ; x ; y (M|m)
                        let start = i + 2;
                        let Some(len) = input[start..].iter().position(|&c| c == b'M' || c == b'm') else {
                            break;
                        };
                        let body = std::str::from_utf8(&input[start..start + len]).unwrap_or("");
                        let release = input[start + len] == b'm';
                        let v: Vec<u16> = body.split(';').filter_map(|s| s.parse().ok()).collect();
                        i = start + len + 1;
                        if v.len() == 3 && v[0] & 3 == 0 && v[0] & 64 == 0 {
                            let kind = if release {
                                TouchKind::Up
                            } else if v[0] & 32 != 0 {
                                TouchKind::Drag
                            } else {
                                TouchKind::Down
                            };
                            out.push(Event::Touch(kind, v[1].saturating_sub(1), v[2].saturating_sub(1)));
                        }
                        continue;
                    }
                    // parameters up to a final byte
                    let start = i + 1;
                    let Some(len) = input[start..].iter().position(|c| (0x40..=0x7e).contains(c)) else { break };
                    let (body, last) = (&input[start..start + len], input[start + len]);
                    i = start + len + 1;
                    let number = |b: &[u8]| std::str::from_utf8(b).ok().and_then(|s| s.parse::<u32>().ok());
                    match (body, last) {
                        (_, b'A') => Key::Up,
                        (_, b'B') => Key::Down,
                        (_, b'C') => Key::Right,
                        (_, b'D') => Key::Left,
                        ([b'?', seq @ ..], b'v') => {
                            out.extend(number(seq).map(Event::Shown));
                            continue;
                        }
                        (n, b'~') => match number(n) {
                            Some(23) => Key::F(11),
                            Some(24) => Key::F(12),
                            _ => continue,
                        },
                        _ => continue,
                    }
                } else {
                    Key::Esc
                }
            }
            b'\r' | b'\n' => Key::Enter,
            0x7f | 0x08 => Key::Backspace,
            b'\t' => Key::Tab,
            0x03 => Key::Back,
            1..=26 => Key::Ctrl((b'a' + b - 1) as char),
            0x20..=0x7e => Key::Char(b as char),
            0x80.. => {
                // a UTF-8 sequence
                let n = match b {
                    0xc0..=0xdf => 1,
                    0xe0..=0xef => 2,
                    0xf0..=0xf7 => 3,
                    _ => continue,
                };
                let end = (i + n).min(input.len());
                let s = std::str::from_utf8(&input[i - 1..end]).ok().and_then(|s| s.chars().next());
                i = end;
                match s {
                    Some(c) => Key::Char(c),
                    None => continue,
                }
            }
            _ => continue,
        };
        out.push(Event::Key(key));
    }
}

/// What a frame's widgets did with focus and touches, carried to the next frame.
#[derive(Default)]
struct WidgetState {
    focus: usize,
    count: usize,
    /// widget a finger is down on
    pressed: Option<usize>,
    /// list being dragged: start row and its scroll position then
    drag: Option<(u16, usize)>,
    /// a frame asked for another one right after it is shown
    again: bool,
    /// letters typed to jump in a list, and when the last one was
    typed: String,
    typed_at: Option<Instant>,
}

/// Makes the app draw a frame ([`Event::Tick`]) when another thread has news for it.
#[derive(Clone)]
pub struct Waker(Arc<OwnedFd>);

impl Waker {
    pub fn wake(&self) {
        // full: it is about to wake up anyway
        unsafe { libc::write(self.0.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
    }
}

pub struct App {
    term: Term,
    tick: Option<Duration>,
    /// the reading end of the wakers' pipe
    woken: Option<OwnedFd>,
    front: Vec<Cell>,
    back: Vec<Cell>,
    state: WidgetState,
}

/// One frame: the screen being drawn, the event and the widgets so far.
pub struct Frame<'a> {
    w: u16,
    h: u16,
    cells: &'a mut Vec<Cell>,
    state: &'a mut WidgetState,
    /// the frame's event; widgets that use it set it to `Event::None`
    pub event: Event,
    next: usize,
}

impl App {
    pub fn new() -> io::Result<App> {
        let term = Term::new()?;
        let n = term.w as usize * term.h as usize;
        let blank = Cell { ch: ' ', fg: THEME.fg, bg: THEME.bg };
        Ok(App {
            term,
            tick: None,
            woken: None,
            front: vec![Cell { ch: '\0', ..blank }; n],
            back: vec![blank; n],
            state: WidgetState::default(),
        })
    }

    /// Also call the frame every `interval` without input (`Event::Tick`), e.g. to show
    /// changing values.
    pub fn tick(mut self, interval: Duration) -> App {
        self.tick = Some(interval);
        self
    }

    /// For a thread that works in the background; instead of a tick, so that nothing wakes the
    /// phone while there is no news.
    pub fn waker(&mut self) -> io::Result<Waker> {
        let mut fds = [0; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let [r, w] = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        self.woken = Some(r);
        Ok(Waker(Arc::new(w)))
    }

    pub fn size(&self) -> (u16, u16) {
        (self.term.w, self.term.h)
    }

    fn frame<F: FnMut(&mut Frame) -> Flow>(&mut self, f: &mut F, event: Event) -> (Flow, Event) {
        let blank = Cell { ch: ' ', fg: THEME.fg, bg: THEME.bg };
        self.back.fill(blank);
        let mut fr = Frame {
            w: self.term.w,
            h: self.term.h,
            cells: &mut self.back,
            state: &mut self.state,
            event,
            next: 0,
        };
        let flow = f(&mut fr);
        let left = fr.event;
        let count = fr.next;
        self.state.count = count;
        if count > 0 && self.state.focus >= count {
            self.state.focus = count - 1;
        }
        (flow, left)
    }

    fn present(&mut self) -> io::Result<()> {
        let mut out = Vec::new();
        let (mut fg, mut bg) = (u32::MAX, u32::MAX);
        let mut at = usize::MAX;
        let w = self.term.w as usize;
        for (i, (b, f)) in self.back.iter().zip(self.front.iter_mut()).enumerate() {
            if b == f {
                continue;
            }
            if at != i {
                let _ = write!(out, "\x1b[{};{}H", i / w + 1, i % w + 1);
            }
            if b.fg != fg {
                fg = b.fg;
                let _ = write!(out, "\x1b[38;2;{};{};{}m", fg >> 16, fg >> 8 & 255, fg & 255);
            }
            if b.bg != bg {
                bg = b.bg;
                let _ = write!(out, "\x1b[48;2;{};{};{}m", bg >> 16, bg >> 8 & 255, bg & 255);
            }
            let mut s = [0u8; 4];
            out.extend_from_slice(b.ch.encode_utf8(&mut s).as_bytes());
            *f = *b;
            at = i + 1;
        }
        if !out.is_empty() {
            let mut so = io::stdout();
            so.write_all(&out)?;
            so.flush()?;
        }
        Ok(())
    }

    /// Run until the closure returns `Flow::Quit`, Back or Esc goes unused, or a signal
    /// (SIGTERM, SIGHUP: fbshell closing the app) arrives.
    pub fn run<F: FnMut(&mut Frame) -> Flow>(mut self, mut f: F) -> io::Result<()> {
        let mut events = vec![Event::None];
        let mut next_tick = self.tick.map(|t| Instant::now() + t);
        let mut buf = [0u8; 256];
        loop {
            for ev in events.drain(..) {
                let (flow, left) = self.frame(&mut f, ev);
                if let Flow::Quit = flow {
                    return Ok(());
                }
                // widgets draw before the app acts on what they return: draw input's
                // effects in a second frame
                let input = matches!(ev, Event::Key(_) | Event::Touch(..));
                match left {
                    Event::Key(Key::Back) | Event::Key(Key::Esc) => return Ok(()),
                    Event::Key(k @ (Key::Up | Key::Left | Key::Down | Key::Right | Key::Tab)) => {
                        let n = self.state.count;
                        if n > 0 {
                            let back = matches!(k, Key::Up | Key::Left);
                            self.state.focus = if back { (self.state.focus + n - 1) % n } else { (self.state.focus + 1) % n };
                        }
                    }
                    _ => {}
                }
                if input {
                    if let (Flow::Quit, _) = self.frame(&mut f, Event::None) {
                        return Ok(());
                    }
                }
            }
            self.present()?;
            if std::mem::take(&mut self.state.again) {
                events.push(Event::None);
                continue;
            }
            if STOP.load(Ordering::Relaxed) {
                return Ok(());
            }
            let timeout = match next_tick {
                Some(t) => t.saturating_duration_since(Instant::now()).as_millis() as i32,
                None => -1,
            };
            let woken = self.woken.as_ref().map_or(-1, |w| w.as_raw_fd());
            let mut pfd = [0, woken].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
            let n = unsafe { libc::poll(pfd.as_mut_ptr(), 2, timeout) };
            if n > 0 && pfd[1].revents & libc::POLLIN != 0 {
                while unsafe { libc::read(woken, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) } > 0 {}
                events.push(Event::Tick);
            }
            if n > 0 && pfd[0].revents != 0 {
                let mut input = Vec::new();
                loop {
                    let r = unsafe { libc::read(0, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                    if r <= 0 {
                        return Ok(()); // the terminal is gone
                    }
                    input.extend_from_slice(&buf[..r as usize]);
                    // the rest of a sequence typed in pieces follows within milliseconds
                    let mut more = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
                    if !incomplete(&input) || unsafe { libc::poll(&mut more, 1, 50) } <= 0 {
                        break;
                    }
                }
                parse(&input, &mut events);
            }
            if let (Some(t), Some(iv)) = (next_tick, self.tick) {
                if Instant::now() >= t {
                    events.push(Event::Tick);
                    next_tick = Some(Instant::now() + iv);
                }
            }
        }
    }
}

/// 3x5 cell digits for [`Frame::big_text`], one bit per cell, rows top down.
fn big_glyph(c: char) -> Option<[u8; 5]> {
    Some(match c {
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 6, 2, 2, 7],
        '2' => [7, 1, 7, 4, 7],
        '3' => [7, 1, 7, 1, 7],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 7, 1, 7],
        '6' => [7, 4, 7, 5, 7],
        '7' => [7, 1, 1, 1, 1],
        '8' => [7, 5, 7, 5, 7],
        '9' => [7, 5, 7, 1, 7],
        '.' => [0, 0, 0, 0, 2],
        ':' => [0, 2, 0, 2, 0],
        '-' => [0, 0, 7, 0, 0],
        ' ' => [0, 0, 0, 0, 0],
        'O' => [7, 5, 5, 5, 7],
        'N' => [6, 5, 5, 5, 5],
        'F' => [7, 4, 6, 4, 4],
        _ => return None,
    })
}

impl Frame<'_> {
    pub fn theme(&self) -> Theme {
        THEME
    }

    pub fn size(&self) -> (u16, u16) {
        (self.w, self.h)
    }

    fn put(&mut self, x: u16, y: u16, ch: char, fg: Color, bg: Option<Color>) {
        if x < self.w && y < self.h {
            let c = &mut self.cells[y as usize * self.w as usize + x as usize];
            c.ch = ch;
            c.fg = fg;
            if let Some(bg) = bg {
                c.bg = bg;
            }
        }
    }

    pub fn fill(&mut self, r: Rect, bg: Color) {
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                self.put(x, y, ' ', THEME.fg, Some(bg));
            }
        }
    }

    /// Text at (x, y) on whatever background is there; cut at the right edge.
    pub fn label(&mut self, x: u16, y: u16, text: &str, fg: Color) {
        for (i, ch) in text.chars().enumerate() {
            self.put(x + i as u16, y, ch, fg, None);
        }
    }

    /// Text centred in a rectangle's middle row, shortened with '~' if needed.
    pub fn label_centered(&mut self, r: Rect, text: &str, fg: Color) {
        let t = fit(text, r.w as usize);
        let x = r.x + (r.w - t.chars().count() as u16) / 2;
        self.label(x, r.y + r.h.saturating_sub(1) / 2, &t, fg);
    }

    /// The title row at the top.
    pub fn header(&mut self, title: &str) {
        self.header_with(title, "Back: close");
    }

    /// The title row with another hint on its right.
    pub fn header_with(&mut self, title: &str, hint: &str) {
        self.fill(Rect::new(0, 0, self.w, 1), THEME.header);
        self.label(1, 0, &fit(title, (self.w as usize).saturating_sub(hint.len() + 3)), THEME.fg);
        self.label(self.w - hint.len() as u16 - 1, 0, hint, THEME.dim);
    }

    /// Digits (and . : - and O N F) three cells wide and five high, coloured blocks.
    pub fn big_text(&mut self, x: u16, y: u16, text: &str, color: Color) {
        let mut cx = x;
        for c in text.chars() {
            let Some(g) = big_glyph(c) else { continue };
            let narrow = c == '.' || c == ':';
            for (row, bits) in g.iter().enumerate() {
                for col in 0..3u16 {
                    if bits & (4 >> col) != 0 {
                        let px = if narrow { cx } else { cx + col };
                        self.put(px, y + row as u16, ' ', color, Some(color));
                    }
                }
            }
            cx += if narrow { 2 } else { 4 };
        }
    }

    /// Width in cells of `big_text`.
    pub fn big_text_width(text: &str) -> u16 {
        let w: u16 = text.chars().filter(|&c| big_glyph(c).is_some()).map(|c| if c == '.' || c == ':' { 2 } else { 4 }).sum();
        w.saturating_sub(1)
    }

    /// Register a widget at `r`: (id, focused, touch on it this frame).
    fn widget(&mut self, r: Rect) -> (usize, bool, Option<(TouchKind, u16, u16)>) {
        let id = self.next;
        self.next += 1;
        let mut touch = None;
        if let Event::Touch(kind, x, y) = self.event {
            let mine = match kind {
                TouchKind::Down => r.contains(x, y),
                _ => self.state.pressed == Some(id),
            };
            if mine {
                touch = Some((kind, x, y));
                if kind == TouchKind::Down {
                    self.state.pressed = Some(id);
                    self.state.focus = id;
                }
                if kind == TouchKind::Up {
                    self.state.pressed = None;
                }
                self.event = Event::None;
            }
        }
        (id, self.state.focus == id, touch)
    }

    fn take_key(&mut self, focused: bool, keys: &[Key]) -> Option<Key> {
        match self.event {
            Event::Key(k) if focused && keys.contains(&k) => {
                self.event = Event::None;
                Some(k)
            }
            _ => None,
        }
    }

    /// A button; true when tapped or Enter is pressed on it.
    pub fn button(&mut self, r: Rect, label: &str) -> bool {
        self.button_colored(r, label, None)
    }

    /// A button showing an on/off state (green while on); true when activated.
    pub fn toggle(&mut self, r: Rect, label: &str, on: bool) -> bool {
        self.button_colored(r, label, Some(if on { THEME.good } else { THEME.panel }))
    }

    fn button_colored(&mut self, r: Rect, label: &str, color: Option<Color>) -> bool {
        let (id, focused, touch) = self.widget(r);
        let tapped = matches!(touch, Some((TouchKind::Up, x, y)) if r.contains(x, y));
        let entered = self.take_key(focused, &[Key::Enter]).is_some();
        let held = self.state.pressed == Some(id);
        let bg = if held {
            THEME.pressed
        } else {
            color.unwrap_or(if focused { THEME.accent } else { THEME.panel })
        };
        self.fill(r, bg);
        if focused && color.is_some() && !held {
            // state colour inside, focus shown by a frame of the accent colour
            self.fill(Rect::new(r.x, r.y, r.w, 1), THEME.accent);
            self.fill(Rect::new(r.x, r.y + r.h - 1, r.w, 1), THEME.accent);
        }
        self.label_centered(r, label, THEME.fg);
        tapped || entered
    }

    /// A horizontal slider over `min..=max`; true when the value changed (touch or drag on
    /// it, Left/Right while focused).
    pub fn slider(&mut self, r: Rect, value: &mut i64, min: i64, max: i64) -> bool {
        let (_, focused, touch) = self.widget(r);
        let old = *value;
        if let Some((_, x, _)) = touch {
            let rel = (x.saturating_sub(r.x)).min(r.w - 1) as i64;
            *value = min + (rel * (max - min) + (r.w as i64 - 1) / 2) / (r.w as i64 - 1).max(1);
        }
        let step = ((max - min) / 20).max(1);
        match self.take_key(focused, &[Key::Left, Key::Right]) {
            Some(Key::Left) => *value -= step,
            Some(Key::Right) => *value += step,
            _ => {}
        }
        *value = (*value).clamp(min, max);
        let filled = if max > min { ((*value - min) * r.w as i64 / (max - min)) as u16 } else { 0 };
        self.fill(r, if focused { 0x3a4558 } else { THEME.panel });
        self.fill(Rect::new(r.x, r.y, filled, r.h), if focused { THEME.pressed } else { THEME.accent });
        *value != old
    }

    /// Typed letters select the next item of the list whose title starts with them: several typed
    /// quickly count together, the same one again goes on to the next item. Call it right before
    /// `list`, which gets the focus, so that Enter opens the item.
    pub fn jump(&mut self, items: &[(String, String)], sel: &mut usize) {
        let Event::Key(Key::Char(c)) = self.event else { return };
        self.event = Event::None;
        let now = Instant::now();
        let s = &mut self.state;
        if s.typed_at.replace(now).map_or(true, |t| now - t > JUMP_PAUSE) {
            s.typed.clear();
        }
        s.focus = self.next;
        if let Some(i) = jump_to(items, &mut s.typed, c, *sel) {
            *sel = i;
        }
    }

    /// A list of two-row items (title, subtitle) with a selection; Up/Down move it while the
    /// list has the focus, a drag scrolls. Returns the item tapped or chosen with Enter.
    pub fn list(&mut self, r: Rect, items: &[(String, String)], sel: &mut usize, top: &mut usize) -> Option<usize> {
        let (_, focused, touch) = self.widget(r);
        let visible = (r.h / 2).max(1) as usize;
        let n = items.len();
        let mut chosen = None;
        let at = |y: u16, top: usize| top + (y.saturating_sub(r.y) / 2) as usize;
        match touch {
            Some((TouchKind::Down, _, y)) => {
                self.state.drag = Some((y, *top));
                if at(y, *top) < n {
                    *sel = at(y, *top);
                }
            }
            Some((TouchKind::Drag, _, y)) => {
                if let Some((y0, t0)) = self.state.drag {
                    let moved = (y as i32 - y0 as i32) / 2;
                    let max_top = n.saturating_sub(visible) as i32;
                    *top = (t0 as i32 - moved).clamp(0, max_top) as usize;
                }
            }
            Some((TouchKind::Up, _, y)) => {
                // a tap (no scrolling) on an item chooses it
                if let Some((y0, t0)) = self.state.drag.take() {
                    if *top == t0 && y.abs_diff(y0) < 2 && r.contains(r.x, y) && at(y, *top) < n {
                        chosen = Some(at(y, *top));
                    }
                }
            }
            None => {}
        }
        if n > 0 {
            let at_edge = (*sel == 0 && self.event == Event::Key(Key::Up))
                || (*sel + 1 >= n && self.event == Event::Key(Key::Down));
            if !at_edge {
                match self.take_key(focused, &[Key::Up, Key::Down, Key::Enter]) {
                    Some(Key::Up) => *sel -= 1,
                    Some(Key::Down) => *sel += 1,
                    Some(Key::Enter) => chosen = Some(*sel),
                    _ => {}
                }
            }
            *sel = (*sel).min(n - 1);
            if touch.is_none() {
                if *sel < *top {
                    *top = *sel;
                } else if *sel >= *top + visible {
                    *top = *sel + 1 - visible;
                }
            }
        }
        self.fill(r, THEME.bg);
        for (i, (title, sub)) in items.iter().enumerate().skip(*top).take(visible) {
            let y = r.y + 2 * (i - *top) as u16;
            if i == *sel {
                let bg = if focused { THEME.accent } else { THEME.panel };
                self.fill(Rect::new(r.x, y, r.w, 2), bg);
            }
            self.label(r.x + 1, y, &fit(title, r.w as usize - 2), THEME.fg);
            self.label(r.x + 1, y + 1, &fit(sub, r.w as usize - 2), if i == *sel { 0xb8c4d8 } else { THEME.dim });
        }
        if n > visible {
            // scroll position on the right edge
            let h = r.h as usize;
            let y = r.y + (*top * h / n) as u16;
            let len = (visible * h / n).max(1) as u16;
            self.fill(Rect::new(r.x + r.w - 1, y, 1, len), THEME.dim);
        }
        chosen
    }

    /// A one-line text field; typed characters go into `text` while it has the focus (or is
    /// tapped). True when Enter is pressed in it. `secret` shows '*' for the characters.
    pub fn input(&mut self, r: Rect, text: &mut String, secret: bool) -> bool {
        let (_, focused, _) = self.widget(r);
        let mut entered = false;
        if focused {
            match self.event {
                Event::Key(Key::Char(c)) => {
                    text.push(c);
                    self.event = Event::None;
                }
                Event::Key(Key::Backspace) => {
                    text.pop();
                    self.event = Event::None;
                }
                Event::Key(Key::Enter) => {
                    entered = true;
                    self.event = Event::None;
                }
                _ => {}
            }
        }
        self.fill(r, if focused { 0x22324a } else { THEME.panel });
        let shown: String = if secret { "*".repeat(text.chars().count()) } else { text.clone() };
        let room = r.w as usize - 2;
        let tail: String = {
            let n = shown.chars().count();
            shown.chars().skip(n.saturating_sub(room)).collect()
        };
        let y = r.y + r.h.saturating_sub(1) / 2;
        self.label(r.x + 1, y, &tail, THEME.fg);
        if focused {
            self.put(r.x + 1 + tail.chars().count() as u16, y, '_', THEME.pressed, None);
        }
        entered
    }

    /// True (and the key used) if Back was pressed: for apps with pages, to go up a level
    /// instead of closing.
    pub fn back(&mut self) -> bool {
        if matches!(self.event, Event::Key(Key::Back) | Event::Key(Key::Esc)) {
            self.event = Event::None;
            return true;
        }
        false
    }

    /// Run another frame as soon as this one is on screen (e.g. to show "please wait"
    /// before doing something slow in the next frame).
    pub fn request_frame(&mut self) {
        self.state.again = true;
    }

    /// Give the focus to the widget registered `n`-th in this frame (e.g. a text field on a
    /// new page).
    pub fn set_focus(&mut self, n: usize) {
        self.state.focus = n;
    }
}

/// Letters typed within this time of each other are the start of one name
const JUMP_PAUSE: Duration = Duration::from_millis(1500);

/// The item to go to from `sel` after `c` was typed behind `typed`, which is brought up to date.
fn jump_to(items: &[(String, String)], typed: &mut String, c: char, sel: usize) -> Option<usize> {
    let find = |start: &str, from: usize| {
        (0..items.len()).map(|i| (from + i) % items.len()).find(|&i| items[i].0.to_lowercase().starts_with(start))
    };
    let letter: String = c.to_lowercase().collect();
    if !typed.is_empty() {
        typed.push_str(&letter);
        if let Some(i) = find(typed, sel) {
            return Some(i);
        }
    }
    *typed = letter;
    find(typed, sel + 1)
}

/// `text` shortened to `width` characters, the last one '~' when cut.
pub fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    text.chars().take(width.saturating_sub(1)).chain(std::iter::once('~')).collect()
}

#[cfg(test)]
mod tests {
    use super::{jump_to, parse, Event, Key};

    #[test]
    fn sequences() {
        let mut ev = Vec::new();
        parse(b"\x1b[A\x1b[23~\x1b[24~\x1b[3~\x1b[?17vx\x1b[H\x1bOC\x1b[1;5D\x1b", &mut ev);
        let k = Event::Key;
        let want = [k(Key::Up), k(Key::F(11)), k(Key::F(12)), Event::Shown(17), k(Key::Char('x')), k(Key::Right), k(Key::Left), k(Key::Esc)];
        assert_eq!(ev, want);
    }

    #[test]
    fn jumps() {
        let items: Vec<(String, String)> =
            ["!Others", "AAOCG", "ACME", "AiR", "BBB", "Black X"].map(|n| (n.to_string(), String::new())).into();
        let mut typed = String::new();
        // one after the other
        assert_eq!(jump_to(&items, &mut typed, 'b', 0), Some(4));
        assert_eq!(jump_to(&items, &mut typed, 'l', 4), Some(5));
        // no "bla...i": a new word, from here on around
        assert_eq!(jump_to(&items, &mut typed, 'a', 5), Some(5));
        assert_eq!(jump_to(&items, &mut typed, 'a', 5), Some(1));
        assert_eq!(typed, "a");
        // the same letter again goes on, unless a name starts with it twice
        assert_eq!(jump_to(&items, &mut typed, 'a', 2), Some(1));
        typed.clear();
        assert_eq!(jump_to(&items, &mut typed, 'a', 1), Some(2));
        assert_eq!(jump_to(&items, &mut typed, 'i', 2), Some(3));
        assert_eq!(jump_to(&items, &mut typed, 'x', 3), None);
        assert_eq!(jump_to(&[], &mut typed, 'x', 0), None);
    }
}

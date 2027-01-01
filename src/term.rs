//! The terminal view: a program on a pseudo-terminal, its output kept as a screen by the
//! vt100 parser and drawn in character cells.

use crate::canvas::Canvas;
use crate::picture::{Announced, Filter, Picture};
use embedded_graphics::mono_font::iso_8859_1::FONT_6X12;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr;

pub const CELL_W: usize = 6;
pub const CELL_H: usize = 12;
const SCROLLBACK: usize = 500;

const DEFAULT_FG: u32 = 0xd8d8d8;
const DEFAULT_BG: u32 = 0x000000;
const CURSOR: u32 = 0x8fbfff;

const ANSI: [u32; 16] = [
    0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
    0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
];

fn index_color(i: u8) -> u32 {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v as u32 };
            let i = i - 16;
            level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6)
        }
        _ => {
            let g = 8 + 10 * (i as u32 - 232);
            g << 16 | g << 8 | g
        }
    }
}

fn color(c: vt100::Color, default: u32, bold: bool) -> u32 {
    match c {
        vt100::Color::Default => default,
        vt100::Color::Idx(i) if bold && i < 8 => index_color(i + 8),
        vt100::Color::Idx(i) => index_color(i),
        vt100::Color::Rgb(r, g, b) => (r as u32) << 16 | (g as u32) << 8 | b as u32,
    }
}

pub struct Session {
    pub master: File,
    pid: libc::pid_t,
    parser: vt100::Parser,
    rows: u16,
    cols: u16,
    filter: Filter,
    text: Vec<u8>,
    pub picture: Option<Picture>,
    /// there was output other than a new picture: the cells need drawing
    pub changed: bool,
}

impl Session {
    /// Start `argv` on a new pseudo-terminal of `rows` x `cols`.
    pub fn spawn(argv: &[&str], rows: u16, cols: u16) -> io::Result<Session> {
        let args: Vec<CString> = argv.iter().map(|a| CString::new(*a).unwrap()).collect();
        let mut ptrs: Vec<*const libc::c_char> = args.iter().map(|a| a.as_ptr()).collect();
        ptrs.push(ptr::null());
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        let (mut master, mut slave) = (0, 0);
        if unsafe { libc::openpty(&mut master, &mut slave, ptr::null_mut(), ptr::null(), &ws) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let term = CString::new("TERM").unwrap();
        let term_val = CString::new("xterm-256color").unwrap();
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            let e = io::Error::last_os_error();
            unsafe {
                libc::close(master);
                libc::close(slave);
            }
            return Err(e);
        }
        if pid == 0 {
            unsafe {
                libc::setsid();
                libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
                libc::dup2(slave, 0);
                libc::dup2(slave, 1);
                libc::dup2(slave, 2);
                if slave > 2 {
                    libc::close(slave);
                }
                libc::close(master);
                // Rust ignores SIGPIPE; programs expect the default
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::setenv(term.as_ptr(), term_val.as_ptr(), 1);
                libc::execvp(ptrs[0], ptrs.as_ptr());
                libc::_exit(127);
            }
        }
        unsafe {
            libc::close(slave);
            let fl = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        Ok(Session {
            master: unsafe { File::from_raw_fd(master) },
            pid,
            parser: vt100::Parser::new(rows, cols, SCROLLBACK),
            rows,
            cols,
            filter: Filter::default(),
            text: Vec::new(),
            picture: None,
            changed: false,
        })
    }

    pub fn fd(&self) -> i32 {
        self.master.as_raw_fd()
    }

    /// Take what the program wrote; false once it has gone (its side of the pty closed).
    pub fn pump(&mut self) -> bool {
        let mut buf = [0u8; 4096];
        loop {
            match self.master.read(&mut buf) {
                Ok(0) => return false,
                Ok(n) => self.take(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return false, // EIO: the program has exited
            }
        }
    }

    fn take(&mut self, output: &[u8]) {
        self.text.clear();
        let announced = self.filter.feed(output, &mut self.text);
        if !self.text.is_empty() {
            self.parser.process(&self.text);
            self.changed = true;
        }
        match announced {
            Some(Announced::Show { name, col, row, w, h, seq }) => {
                let before = self.picture.as_ref().map(Picture::area);
                self.picture = Picture::load(self.picture.take(), &name, (col, row), (w, h), seq).ok();
                // the cells that only the one before covered
                self.changed |= before.is_some() && before != self.picture.as_ref().map(Picture::area);
            }
            Some(Announced::Hide) => {
                self.changed |= self.picture.take().is_some();
            }
            None => {}
        }
        // a picture belongs to the program's own screen, not to the shell's behind it
        if self.picture.is_some() && !self.parser.screen().alternate_screen() {
            self.picture = None;
            self.changed = true;
        }
    }

    pub fn send(&mut self, input: &[u8]) {
        let _ = self.master.write_all(input);
    }

    /// The program asked for mouse reports (touches go to it then).
    pub fn wants_mouse(&self) -> bool {
        self.parser.screen().mouse_protocol_mode() != vt100::MouseProtocolMode::None
    }

    /// Report a touch at cell (col, row) as an xterm mouse event of the left button, in
    /// the encoding the program asked for: `kind` 0 press, 1 drag, 2 release.
    pub fn mouse(&mut self, kind: u8, col: u16, row: u16) {
        use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};
        let screen = self.parser.screen();
        let wanted = match screen.mouse_protocol_mode() {
            Mode::None => false,
            Mode::Press => kind == 0,
            Mode::PressRelease => kind != 1,
            Mode::ButtonMotion | Mode::AnyMotion => true,
        };
        if !wanted {
            return;
        }
        let (c, r) = (col.min(self.cols - 1) + 1, row.min(self.rows - 1) + 1);
        let bytes = match screen.mouse_protocol_encoding() {
            Enc::Sgr => {
                let b = if kind == 1 { 32 } else { 0 };
                format!("\x1b[<{b};{c};{r}{}", if kind == 2 { 'm' } else { 'M' }).into_bytes()
            }
            _ => {
                let b: u8 = match kind {
                    0 => 0,
                    1 => 32,
                    _ => 3,
                };
                vec![0x1b, b'[', b'M', 32 + b, (32 + c.min(223)) as u8, (32 + r.min(223)) as u8]
            }
        };
        self.send(&bytes);
    }

    /// The program asked for application cursor keys (ESC O A instead of ESC [ A).
    pub fn app_cursor(&self) -> bool {
        self.parser.screen().application_cursor()
    }

    /// Lines scrolled back from the bottom (0: the live screen).
    pub fn scrollback(&self) -> usize {
        self.parser.screen().scrollback()
    }

    pub fn set_scrollback(&mut self, lines: usize) {
        self.parser.set_scrollback(lines);
    }

    pub fn draw(&self, c: &mut Canvas, y0: i32) {
        let font = &FONT_6X12;
        let screen = self.parser.screen();
        let mut s = String::new();
        c.fill(0, y0, c.w as i32, c.h as i32 - y0, DEFAULT_BG);
        for row in 0..self.rows {
            for col in 0..self.cols {
                let Some(cell) = screen.cell(row, col) else { continue };
                let mut fg = color(cell.fgcolor(), DEFAULT_FG, cell.bold());
                let mut bg = color(cell.bgcolor(), DEFAULT_BG, false);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let x = (col as usize * CELL_W) as i32;
                let y = y0 + (row as usize * CELL_H) as i32;
                if bg != DEFAULT_BG {
                    c.fill(x, y, CELL_W as i32, CELL_H as i32, bg);
                }
                s.clear();
                s.push_str(&cell.contents());
                if !s.is_empty() && s != " " {
                    c.text(x, y, &s, font, fg, None);
                }
                if cell.underline() {
                    c.fill(x, y + CELL_H as i32 - 1, CELL_W as i32, 1, fg);
                }
            }
        }
        if !screen.hide_cursor() && screen.scrollback() == 0 {
            let (row, col) = screen.cursor_position();
            let x = (col as usize * CELL_W) as i32;
            let y = y0 + (row as usize * CELL_H) as i32;
            c.fill(x, y + CELL_H as i32 - 2, CELL_W as i32, 2, CURSOR);
        }
    }
}

impl Drop for Session {
    /// Hang up on the program (as a closed terminal does); kill it if it stays.
    fn drop(&mut self) {
        unsafe {
            libc::kill(-self.pid, libc::SIGHUP);
            for _ in 0..50 {
                if libc::waitpid(self.pid, ptr::null_mut(), libc::WNOHANG) != 0 {
                    return;
                }
                libc::usleep(10_000);
            }
            libc::kill(-self.pid, libc::SIGKILL);
            libc::waitpid(self.pid, ptr::null_mut(), 0);
        }
    }
}

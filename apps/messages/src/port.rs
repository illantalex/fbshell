//! The modem's serial port: commands and their answers, and what it says by itself.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq)]
pub enum Fault {
    /// the modem's own error
    Refused(String),
    /// no answer in time
    Silent,
    /// the port is gone
    Gone,
}

pub struct Port {
    file: File,
    rx: Vec<u8>,
    /// lines that are not part of an answer
    pub news: VecDeque<String>,
    /// the last message was given to the modem completely: without an answer it may have gone out
    pub given: bool,
}

/// The serial ports that may take AT commands: those whose USB interface says so first
pub fn candidates() -> Vec<PathBuf> {
    let mut v: Vec<(bool, PathBuf)> = fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("ttyUSB") || n.starts_with("ttyACM"))
        .map(|n| {
            // ttyUSB: the port's device is below the interface's; ttyACM: it is the interface
            let dir = Path::new("/sys/class/tty").join(&n).join("device");
            let name = ["interface", "../interface"].iter().find_map(|f| fs::read_to_string(dir.join(f)).ok());
            let at = name.is_some_and(|i| i.split_whitespace().any(|w| w == "AT" || w == "Modem"));
            (!at, Path::new("/dev").join(n))
        })
        .collect();
    v.sort();
    v.into_iter().map(|p| p.1).collect()
}

impl Port {
    pub fn open(path: &Path) -> io::Result<Port> {
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(path)?;
        unsafe {
            let fd = file.as_raw_fd();
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(fd, &mut t);
            libc::cfmakeraw(&mut t);
            t.c_cflag |= libc::CLOCAL | libc::CREAD;
            libc::tcsetattr(fd, libc::TCSANOW, &t);
            libc::tcflush(fd, libc::TCIOFLUSH);
        }
        Ok(Port { file, rx: Vec::new(), news: VecDeque::new(), given: false })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// What has come, within `wait`; false if nothing did
    fn read(&mut self, wait: Duration) -> Result<bool, Fault> {
        let mut p = libc::pollfd { fd: self.fd(), events: libc::POLLIN, revents: 0 };
        let n = unsafe { libc::poll(&mut p, 1, wait.as_millis().min(60_000) as i32) };
        if n <= 0 {
            return Ok(false);
        }
        let mut buf = [0; 4096];
        match self.file.read(&mut buf) {
            Ok(0) => Err(Fault::Gone),
            Ok(n) => {
                self.rx.extend_from_slice(&buf[..n]);
                Ok(true)
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) && p.revents & libc::POLLHUP == 0 => Ok(false),
            Err(_) => Err(Fault::Gone),
        }
    }

    fn line(&mut self) -> Option<String> {
        let end = self.rx.iter().position(|b| *b == b'\n')?;
        let line: Vec<u8> = self.rx.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line).trim().to_string())
    }

    /// What the modem says by itself, as far as it is there
    pub fn listen(&mut self) -> Result<(), Fault> {
        while self.read(Duration::ZERO)? {}
        while let Some(l) = self.line() {
            self.news.extend((!l.is_empty()).then_some(l));
        }
        Ok(())
    }

    fn write(&mut self, mut data: &[u8]) -> Result<(), Fault> {
        let end = Instant::now() + Duration::from_secs(5);
        while !data.is_empty() {
            match self.file.write(data) {
                Ok(n) => data = &data[n..],
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                    if Instant::now() > end {
                        return Err(Fault::Silent);
                    }
                    let mut p = libc::pollfd { fd: self.fd(), events: libc::POLLOUT, revents: 0 };
                    unsafe { libc::poll(&mut p, 1, 500) };
                }
                Err(_) => return Err(Fault::Gone),
            }
        }
        Ok(())
    }

    /// The lines between the command and its OK. `wait` is for each of them
    pub fn command(&mut self, command: &str, wait: Duration) -> Result<Vec<String>, Fault> {
        self.listen()?;
        // a rest of a line belongs to something before
        self.rx.clear();
        self.write(format!("{command}\r").as_bytes())?;
        self.answer(command, wait)
    }

    fn answer(&mut self, command: &str, wait: Duration) -> Result<Vec<String>, Fault> {
        // "+CMGL" of AT+CMGL=4: lines that start with another command's name are news
        let name = command.strip_prefix("AT").unwrap_or("").split(['=', '?']).next().unwrap_or("");
        let mut lines: Vec<String> = Vec::new();
        let mut end = Instant::now() + wait;
        loop {
            while let Some(l) = self.line() {
                end = Instant::now() + wait;
                match l.as_str() {
                    "" => {}
                    "OK" => return Ok(lines),
                    "ERROR" => return Err(Fault::Refused("the modem refused it".into())),
                    l if l.starts_with("+CMS ERROR") || l.starts_with("+CME ERROR") => {
                        return Err(Fault::Refused(format!("the modem refused it ({})", &l[1..])));
                    }
                    l if l == command => {} // the echo
                    l if news(l) && !(name.len() > 1 && l.starts_with(name)) => self.news.push_back(l.into()),
                    l => lines.push(l.into()),
                }
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Fault::Silent);
            }
            self.read(left)?;
        }
    }

    /// AT+CMGS and the like: the command, the modem's "> ", the message, its answer
    pub fn message(&mut self, command: &str, hex: &str, wait: Duration) -> Result<Vec<String>, Fault> {
        self.given = false;
        self.listen()?;
        self.rx.clear();
        self.write(format!("{command}\r").as_bytes())?;
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            // the prompt has no end of line
            if self.rx.windows(2).any(|w| w == b"> ") {
                break;
            }
            while let Some(l) = self.line() {
                if l.contains("ERROR") {
                    return Err(Fault::Refused(format!("the modem refused it ({l})")));
                }
                if news(&l) {
                    self.news.push_back(l);
                }
            }
            if Instant::now() > end {
                // Escape: out of the message again, nothing is sent
                let _ = self.write(b"\x1b");
                return Err(Fault::Refused("the modem does not take the message".into()));
            }
            self.read(Duration::from_millis(500))?;
        }
        self.rx.clear();
        self.given = true;
        self.write(format!("{hex}\x1a").as_bytes())?;
        self.answer(command, wait).map(|v| v.into_iter().filter(|l| !l.ends_with(hex)).collect())
    }
}

/// Lines that the modem sends without being asked
fn news(line: &str) -> bool {
    line.starts_with(['+', '*']) || ["RING", "NO CARRIER", "SMS DONE", "PB DONE", "VOICE CALL", "MISSED_CALL"].iter().any(|n| line.starts_with(n))
}

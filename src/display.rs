//! Display power: the backlight's `bl_power` (4, powerdown, is off) and the power key (an
//! evdev device with KEY_POWER). While fbshell runs it switches the display itself; its pid
//! in /run/fbshell.pid tells a daemon that would otherwise do it on the power key (on the P1i
//! p1ibat) to leave that to fbshell.

use crate::touch::{event_devices, eviocg, test_bit, InputEvent, EV_KEY};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const KEY_POWER: u16 = 116;
const BTN_TOUCH: u16 = 0x14a;
const PID_FILE: &str = "/run/fbshell.pid";
/// Held longer, the press is not a display switch (p1ibat reboots after 3 s)
const SHORT_PRESS: Duration = Duration::from_secs(2);

pub struct Backlight {
    bl_power: PathBuf,
}

impl Backlight {
    /// The first backlight in /sys/class/backlight.
    pub fn find() -> Option<Backlight> {
        let mut dirs: Vec<_> = fs::read_dir("/sys/class/backlight").ok()?.flatten().map(|e| e.path()).collect();
        dirs.sort();
        dirs.into_iter().map(|d| d.join("bl_power")).find(|p| p.exists()).map(|bl_power| Backlight { bl_power })
    }

    pub fn is_on(&self) -> bool {
        fs::read_to_string(&self.bl_power).map_or(true, |s| s.trim() == "0")
    }

    pub fn set(&self, on: bool) {
        let _ = fs::write(&self.bl_power, if on { "0\n" } else { "4\n" });
    }
}

/// /run/fbshell.pid while fbshell owns the display; removed when dropped.
pub struct Owner;

impl Owner {
    pub fn claim() -> Option<Owner> {
        fs::write(PID_FILE, format!("{}\n", std::process::id())).ok().map(|_| Owner)
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = fs::remove_file(PID_FILE);
    }
}

pub struct PowerKey {
    file: File,
    down_at: Option<Instant>,
}

impl PowerKey {
    /// The first input device with a power key that is not a touchscreen.
    pub fn open() -> Option<PowerKey> {
        event_devices().into_iter().find_map(|p| {
            let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(p).ok()?;
            let mut keys = [0u8; 96];
            unsafe {
                libc::ioctl(file.as_raw_fd(), eviocg(0x20 + EV_KEY as u32, keys.len()) as _, keys.as_mut_ptr());
            }
            (test_bit(&keys, KEY_POWER) && !test_bit(&keys, BTN_TOUCH)).then_some(PowerKey { file, down_at: None })
        })
    }

    pub fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    /// Read what is pending: Some(true) for a short press (on its release), None once the
    /// device is gone (its daemon restarted: open it again).
    pub fn read(&mut self) -> Option<bool> {
        let mut pressed = false;
        let mut ev = [InputEvent::default(); 16];
        let size = std::mem::size_of::<InputEvent>();
        loop {
            let buf = unsafe { std::slice::from_raw_parts_mut(ev.as_mut_ptr() as *mut u8, size * ev.len()) };
            let n = match self.file.read(buf) {
                Ok(n) if n >= size => n / size,
                Ok(_) => return None,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => return None,
            };
            for e in &ev[..n] {
                if e.kind != EV_KEY || e.code != KEY_POWER {
                    continue;
                }
                match e.value {
                    1 => self.down_at = Some(Instant::now()),
                    0 => pressed |= self.down_at.take().map_or(false, |t| t.elapsed() < SHORT_PRESS),
                    _ => {}
                }
            }
        }
        Some(pressed)
    }
}

/// Tells when input devices come and go (/dev/input), to find the power key again.
pub struct InputWatch {
    fd: i32,
}

impl InputWatch {
    pub fn new() -> Option<InputWatch> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let path = b"/dev/input\0";
        if unsafe { libc::inotify_add_watch(fd, path.as_ptr() as *const libc::c_char, libc::IN_CREATE | libc::IN_ATTRIB) } < 0 {
            unsafe { libc::close(fd) };
            return None;
        }
        Some(InputWatch { fd })
    }

    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// Drain the pending notifications.
    pub fn drain(&self) {
        let mut buf = [0u8; 1024];
        while unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) } > 0 {}
    }
}

impl Drop for InputWatch {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

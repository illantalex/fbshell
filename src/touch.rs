//! Touchscreen: the first evdev device with absolute X/Y and BTN_TOUCH, its range mapped to
//! screen pixels (drivers report the panel's calibrated range, e.g. touchscreen-min-x and
//! touchscreen-size-x in the device tree).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

pub(crate) const EV_SYN: u16 = 0;
pub(crate) const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const BTN_TOUCH: u16 = 0x14a;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;

/// struct input_event: the kernel's timeval uses unsigned longs, as wide as usize.
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct InputEvent {
    pub sec: usize,
    pub usec: usize,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// _IOR('E', nr, size) / _IOC(READ, 'E', nr, size)
pub(crate) const fn eviocg(nr: u32, size: usize) -> libc::c_ulong {
    (2 << 30 | (size as u32) << 16 | (b'E' as u32) << 8 | nr) as libc::c_ulong
}

pub(crate) fn test_bit(bits: &[u8], n: u16) -> bool {
    bits.get(n as usize / 8).map_or(false, |b| b & 1 << (n % 8) != 0)
}

/// /dev/input/event*, in order.
pub(crate) fn event_devices() -> Vec<std::path::PathBuf> {
    let mut paths: Vec<_> = fs::read_dir("/dev/input")
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().map_or(false, |n| n.to_string_lossy().starts_with("event")))
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Touch {
    Down(i32, i32),
    Move(i32, i32),
    Up(i32, i32),
}

impl Touch {
    pub fn y(self) -> i32 {
        let (Touch::Down(_, y) | Touch::Move(_, y) | Touch::Up(_, y)) = self;
        y
    }
}

pub struct Touchscreen {
    file: File,
    range: [(i32, i32); 2],
    size: (i32, i32),
    raw: (i32, i32),
    touching: bool,
    was_touching: bool,
    pos: Option<(i32, i32)>,
}

impl Touchscreen {
    /// The first touchscreen in /dev/input, mapped to a screen of `w` x `h` pixels.
    pub fn open(w: usize, h: usize) -> Option<Touchscreen> {
        event_devices().into_iter().find_map(|p| Self::probe(&p, w as i32, h as i32).ok().flatten())
    }

    fn probe(path: &std::path::Path, w: i32, h: i32) -> io::Result<Option<Touchscreen>> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
        let fd = file.as_raw_fd();
        let mut abs = [0u8; 8];
        let mut keys = [0u8; 96];
        unsafe {
            libc::ioctl(fd, eviocg(0x20 + EV_ABS as u32, abs.len()) as _, abs.as_mut_ptr());
            libc::ioctl(fd, eviocg(0x20 + EV_KEY as u32, keys.len()) as _, keys.as_mut_ptr());
        }
        if !test_bit(&abs, ABS_X) || !test_bit(&abs, ABS_Y) || !test_bit(&keys, BTN_TOUCH) {
            return Ok(None);
        }
        let mut range = [(0, 0); 2];
        for (i, axis) in [ABS_X, ABS_Y].into_iter().enumerate() {
            let mut info = AbsInfo::default();
            let req = eviocg(0x40 + axis as u32, std::mem::size_of::<AbsInfo>());
            if unsafe { libc::ioctl(fd, req as _, &mut info) } < 0 || info.maximum <= info.minimum {
                return Ok(None);
            }
            range[i] = (info.minimum, info.maximum);
        }
        Ok(Some(Touchscreen {
            file,
            range,
            size: (w, h),
            raw: (0, 0),
            touching: false,
            was_touching: false,
            pos: None,
        }))
    }

    pub fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    fn map(&self) -> (i32, i32) {
        let scale = |v: i32, (lo, hi): (i32, i32), n: i32| ((v - lo) * (n - 1) / (hi - lo)).clamp(0, n - 1);
        (scale(self.raw.0, self.range[0], self.size.0), scale(self.raw.1, self.range[1], self.size.1))
    }

    /// Read what is pending; one Touch per completed report that changed something.
    pub fn read(&mut self) -> Vec<Touch> {
        let mut out = Vec::new();
        let mut ev = [InputEvent::default(); 32];
        let size = std::mem::size_of::<InputEvent>();
        loop {
            let buf = unsafe { std::slice::from_raw_parts_mut(ev.as_mut_ptr() as *mut u8, size * ev.len()) };
            let n = match self.file.read(buf) {
                Ok(n) if n >= size => n / size,
                _ => break,
            };
            for e in &ev[..n] {
                match (e.kind, e.code) {
                    (EV_ABS, ABS_X) => self.raw.0 = e.value,
                    (EV_ABS, ABS_Y) => self.raw.1 = e.value,
                    (EV_KEY, BTN_TOUCH) => self.touching = e.value != 0,
                    (EV_SYN, SYN_REPORT) => {
                        // the pen-up report carries no trustworthy position: use the last one
                        match (self.was_touching, self.touching) {
                            (false, true) => {
                                let p = self.map();
                                self.pos = Some(p);
                                out.push(Touch::Down(p.0, p.1));
                            }
                            (true, true) => {
                                let p = self.map();
                                if self.pos != Some(p) {
                                    self.pos = Some(p);
                                    out.push(Touch::Move(p.0, p.1));
                                }
                            }
                            (true, false) => {
                                if let Some(p) = self.pos.take() {
                                    out.push(Touch::Up(p.0, p.1));
                                }
                            }
                            (false, false) => {}
                        }
                        self.was_touching = self.touching;
                    }
                    _ => {}
                }
            }
        }
        out
    }
}

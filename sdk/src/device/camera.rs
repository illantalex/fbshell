//! Cameras through V4L2 (/dev/videoN) that give a viewfinder in NV12, and photos as whole JPEG
//! files or only as such frames. The camera has power only while it streams.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::ptr;
use std::time::Duration;

const CAPTURE: u32 = 1;
const MMAP: u32 = 1;
const CAP_VIDEO_CAPTURE: u32 = 1;
const CAP_STREAMING: u32 = 0x0400_0000;
const BUF_FLAG_ERROR: u32 = 0x40;
const FRMSIZE_DISCRETE: u32 = 1;
const CTRL_FLAG_DISABLED: u32 = 1;

pub const NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const JPEG: u32 = u32::from_le_bytes(*b"JPEG");

pub const BRIGHTNESS: u32 = 0x0098_0900;
pub const ZOOM: u32 = 0x009a_090d;
/// see [`WHITE_BALANCES`]
pub const WHITE_BALANCE: u32 = 0x009a_0914;
const AUTO_FOCUS_START: u32 = 0x009a_091c;
const AUTO_FOCUS_STATUS: u32 = 0x009a_091e;
const FLASH_LED_MODE: u32 = 0x009c_0901;
const FLASH_TIMEOUT: u32 = 0x009c_0906;
const FLASH_INTENSITY: u32 = 0x009c_0907;
const FLASH_FAULT: u32 = 0x009c_090a;
/// a value of FLASH_LED_MODE
const LED_MODE_FLASH: i32 = 1;

/// The values of [`WHITE_BALANCE`] with their names.
pub const WHITE_BALANCES: [(i32, &str); 6] =
    [(1, "Auto"), (6, "Daylight"), (8, "Cloudy"), (2, "Lamp"), (3, "Fluoresc."), (9, "Shade")];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Busy,
    Sharp,
    Failed,
}

/// Why a flash was left out or cut short.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlashFault {
    TooHot,
    TooLong,
    Other,
}

impl FlashFault {
    fn from_bits(bits: i32) -> Option<FlashFault> {
        match bits {
            0 => None,
            // the chip or the LED
            b if b & (1 << 2 | 1 << 8) != 0 => Some(FlashFault::TooHot),
            b if b & 1 << 1 != 0 => Some(FlashFault::TooLong),
            _ => Some(FlashFault::Other),
        }
    }
}

#[repr(C)]
struct Capability {
    names: [u8; 80],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct FmtDesc {
    index: u32,
    kind: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    reserved: [u32; 4],
}

#[repr(C)]
struct FrmSize {
    index: u32,
    pixelformat: u32,
    kind: u32,
    size: [u32; 6],
    reserved: [u32; 2],
}

#[repr(C)]
struct Format {
    kind: u32,
    /// the kernel's union holds pointers
    #[cfg(target_pointer_width = "64")]
    pad: u32,
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    rest: [u32; 44],
}

#[repr(C)]
struct RequestBuffers {
    count: u32,
    kind: u32,
    memory: u32,
    reserved: [u32; 2],
}

/// With 64-bit times also on 32-bit machines, as the kernel's own
#[repr(C)]
struct Buffer {
    index: u32,
    kind: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: [i64; 2],
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    offset: usize,
    length: u32,
    reserved: [u32; 2],
}

#[repr(C)]
struct Control {
    id: u32,
    value: i32,
}

#[repr(C)]
struct QueryCtrl {
    id: u32,
    kind: u32,
    name: [u8; 32],
    minimum: i32,
    maximum: i32,
    step: i32,
    default: i32,
    flags: u32,
    reserved: [u32; 2],
}

#[repr(C)]
struct QueryMenu {
    id: u32,
    index: u32,
    name: [u8; 32],
    reserved: u32,
}

const fn ioc<T>(dir: u32, nr: u32) -> libc::c_ulong {
    (dir << 30 | (std::mem::size_of::<T>() as u32) << 16 | (b'V' as u32) << 8 | nr) as libc::c_ulong
}
const W: u32 = 1;
const R: u32 = 2;
const WR: u32 = 3;

fn zeroed<T>() -> T {
    // only used for the plain structs above
    unsafe { std::mem::zeroed() }
}

struct Map {
    at: *mut libc::c_void,
    len: usize,
}

impl Drop for Map {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.at, self.len) };
    }
}

// the mappings are only read, through &mut Camera
unsafe impl Send for Map {}

pub struct Camera {
    file: File,
    maps: Vec<Map>,
    streaming: bool,
    /// the viewfinder's largest size up to 320x240
    pub viewfinder: (usize, usize),
    /// it gives photos as JPEG files; otherwise a photo is a frame of the viewfinder
    pub jpeg: bool,
    /// sizes of photos, largest first
    pub photos: Vec<(usize, usize)>,
}

impl Camera {
    /// The cameras with a viewfinder, those that make JPEG files first. Never empty.
    pub fn all() -> io::Result<Vec<Camera>> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir("/dev")?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("video"))
            .map(|e| e.path())
            .collect();
        paths.sort();
        let mut cameras: Vec<Camera> = paths.iter().filter_map(|p| Camera::open(p).ok()).collect();
        cameras.sort_by_key(|c| !c.jpeg);
        if cameras.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no camera found"));
        }
        Ok(cameras)
    }

    fn open(path: &PathBuf) -> io::Result<Camera> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut c = Camera { file, maps: Vec::new(), streaming: false, viewfinder: (0, 0), jpeg: false, photos: Vec::new() };
        let mut cap: Capability = zeroed();
        c.ioctl(ioc::<Capability>(R, 0), &mut cap)?;
        let unsupported = || io::Error::from(io::ErrorKind::Unsupported);
        if cap.device_caps & (CAP_VIDEO_CAPTURE | CAP_STREAMING) != CAP_VIDEO_CAPTURE | CAP_STREAMING {
            return Err(unsupported());
        }
        let formats: Vec<u32> = (0..32)
            .map_while(|index| {
                let mut f = FmtDesc { index, kind: CAPTURE, ..zeroed() };
                c.ioctl(ioc::<FmtDesc>(WR, 2), &mut f).ok().map(|()| f.pixelformat)
            })
            .collect();
        if !formats.contains(&NV12) {
            return Err(unsupported());
        }
        let small = c.sizes(NV12).into_iter().filter(|&(w, h)| w <= 320 && h <= 240);
        c.viewfinder = small.max_by_key(|(w, h)| w * h).ok_or_else(unsupported)?;
        c.photos = if formats.contains(&JPEG) { c.sizes(JPEG) } else { Vec::new() };
        c.photos.sort_by_key(|(w, h)| std::cmp::Reverse(w * h));
        c.jpeg = !c.photos.is_empty();
        if !c.jpeg {
            c.photos.push(c.viewfinder);
        }
        Ok(c)
    }

    fn ioctl<T>(&self, req: libc::c_ulong, arg: &mut T) -> io::Result<()> {
        loop {
            if unsafe { libc::ioctl(self.file.as_raw_fd(), req as _, arg as *mut T) } >= 0 {
                return Ok(());
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }

    fn sizes(&self, pixelformat: u32) -> Vec<(usize, usize)> {
        (0..64)
            .map_while(|index| {
                let mut s = FrmSize { index, pixelformat, ..zeroed() };
                self.ioctl(ioc::<FrmSize>(WR, 74), &mut s).ok()?;
                (s.kind == FRMSIZE_DISCRETE).then_some((s.size[0] as usize, s.size[1] as usize))
            })
            .collect()
    }

    pub fn get(&self, id: u32) -> io::Result<i32> {
        let mut c = Control { id, value: 0 };
        self.ioctl(ioc::<Control>(WR, 27), &mut c)?;
        Ok(c.value)
    }

    pub fn set(&self, id: u32, value: i32) -> io::Result<()> {
        self.ioctl(ioc::<Control>(WR, 28), &mut Control { id, value })
    }

    /// A control's smallest and largest value, if the camera has it.
    pub fn range(&self, id: u32) -> Option<(i32, i32)> {
        let mut q = QueryCtrl { id, ..zeroed() };
        self.ioctl(ioc::<QueryCtrl>(WR, 36), &mut q).ok()?;
        (q.flags & CTRL_FLAG_DISABLED == 0).then_some((q.minimum, q.maximum))
    }

    /// Those of [`WHITE_BALANCES`] the camera has.
    pub fn white_balances(&self) -> Vec<(i32, &'static str)> {
        let has = |index: i32| {
            let mut m = QueryMenu { id: WHITE_BALANCE, index: index as u32, ..zeroed() };
            self.ioctl(ioc::<QueryMenu>(WR, 37), &mut m).is_ok()
        };
        WHITE_BALANCES.into_iter().filter(|&(v, _)| has(v)).collect()
    }

    pub fn can_focus(&self) -> bool {
        self.range(AUTO_FOCUS_STATUS).is_some()
    }

    /// Focus once, while the viewfinder goes on; then ask [`Camera::focus`] until it is done.
    pub fn start_focus(&self) -> io::Result<()> {
        self.set(AUTO_FOCUS_START, 1)
    }

    pub fn focus(&self) -> Focus {
        match self.get(AUTO_FOCUS_STATUS) {
            Ok(v) if v & 1 != 0 => Focus::Busy,
            Ok(v) if v & 2 != 0 => Focus::Sharp,
            _ => Focus::Failed,
        }
    }

    pub fn has_flash(&self) -> bool {
        let mut m = QueryMenu { id: FLASH_LED_MODE, index: LED_MODE_FLASH as u32, ..zeroed() };
        self.ioctl(ioc::<QueryMenu>(WR, 37), &mut m).is_ok()
    }

    /// The flash's weakest and strongest current in mA.
    pub fn flash_range(&self) -> Option<(i32, i32)> {
        self.range(FLASH_INTENSITY)
    }

    /// The flash for the next photo with this current in mA, or none. The camera keeps the
    /// setting, also for other programs: switch it off after the photo.
    pub fn set_flash(&self, ma: Option<i32>) -> io::Result<()> {
        if let Some(ma) = ma {
            if let Some((min, max)) = self.flash_range() {
                self.set(FLASH_INTENSITY, ma.clamp(min, max))?;
            }
            if let Some((_, max)) = self.range(FLASH_TIMEOUT) {
                self.set(FLASH_TIMEOUT, max)?;
            }
        }
        self.set(FLASH_LED_MODE, if ma.is_some() { LED_MODE_FLASH } else { 0 })
    }

    /// What was wrong with the last flash; ask after [`Camera::stop`].
    pub fn flash_fault(&self) -> Option<FlashFault> {
        self.get(FLASH_FAULT).ok().and_then(FlashFault::from_bits)
    }

    pub fn streaming(&self) -> bool {
        self.streaming
    }

    /// Start giving frames of this format and size.
    pub fn start(&mut self, pixelformat: u32, size: (usize, usize), buffers: u32) -> io::Result<()> {
        self.stop();
        let r = self.try_start(pixelformat, size, buffers);
        if r.is_err() {
            self.stop();
        }
        r
    }

    fn try_start(&mut self, pixelformat: u32, size: (usize, usize), buffers: u32) -> io::Result<()> {
        let mut f = Format { kind: CAPTURE, width: size.0 as u32, height: size.1 as u32, pixelformat, ..zeroed() };
        self.ioctl(ioc::<Format>(WR, 5), &mut f)?;
        if (f.width as usize, f.height as usize, f.pixelformat) != (size.0, size.1, pixelformat) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut r = RequestBuffers { count: buffers, kind: CAPTURE, memory: MMAP, reserved: [0; 2] };
        self.ioctl(ioc::<RequestBuffers>(WR, 8), &mut r)?;
        for index in 0..r.count {
            let mut b = Buffer { index, kind: CAPTURE, memory: MMAP, ..zeroed() };
            self.ioctl(ioc::<Buffer>(WR, 9), &mut b)?;
            let len = b.length as usize;
            let at = unsafe {
                libc::mmap(ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, self.file.as_raw_fd(), b.offset as libc::off_t)
            };
            if at == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            self.maps.push(Map { at, len });
            self.queue(index)?;
        }
        self.ioctl(ioc::<u32>(W, 18), &mut CAPTURE.clone())?;
        self.streaming = true;
        Ok(())
    }

    pub fn stop(&mut self) {
        let _ = self.ioctl(ioc::<u32>(W, 19), &mut CAPTURE.clone());
        self.streaming = false;
        self.maps.clear();
        let mut r = RequestBuffers { count: 0, kind: CAPTURE, memory: MMAP, reserved: [0; 2] };
        let _ = self.ioctl(ioc::<RequestBuffers>(WR, 8), &mut r);
    }

    fn queue(&self, index: u32) -> io::Result<()> {
        let mut b = Buffer { index, kind: CAPTURE, memory: MMAP, ..zeroed() };
        self.ioctl(ioc::<Buffer>(WR, 15), &mut b)
    }

    fn ready(&self, timeout: Duration) -> bool {
        let mut p = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut p, 1, timeout.as_millis() as i32) > 0 }
    }

    /// The newest frame, copied into `out` (reading the camera's own memory is slow); false
    /// if none came in time. A frame that is not whole is an error.
    pub fn frame(&mut self, timeout: Duration, out: &mut Vec<u8>) -> io::Result<bool> {
        if !self.ready(timeout) {
            return Ok(false);
        }
        let mut newest: Option<Buffer> = None;
        while newest.is_none() || self.ready(Duration::ZERO) {
            let mut b = Buffer { kind: CAPTURE, memory: MMAP, ..zeroed() };
            self.ioctl(ioc::<Buffer>(WR, 17), &mut b)?;
            if let Some(old) = newest.replace(b) {
                self.queue(old.index)?;
            }
        }
        let Some(b) = newest else { return Ok(false) };
        let whole = b.flags & BUF_FLAG_ERROR == 0;
        out.clear();
        if let Some(m) = self.maps.get(b.index as usize).filter(|_| whole) {
            let len = (b.bytesused as usize).min(m.len);
            out.extend_from_slice(unsafe { std::slice::from_raw_parts(m.at as *const u8, len) });
        }
        self.queue(b.index)?;
        if whole {
            Ok(true)
        } else {
            Err(io::ErrorKind::InvalidData.into())
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn flash_faults() {
        let f = FlashFault::from_bits;
        assert_eq!([f(0), f(0x100), f(0x04), f(0x102)], [None, Some(FlashFault::TooHot), Some(FlashFault::TooHot), Some(FlashFault::TooHot)]);
        assert_eq!([f(0x02), f(0x01)], [Some(FlashFault::TooLong), Some(FlashFault::Other)]);
    }

    #[test]
    fn kernel_sizes() {
        let wide = cfg!(target_pointer_width = "64");
        assert_eq!(size_of::<Capability>(), 104);
        assert_eq!(size_of::<FmtDesc>(), 64);
        assert_eq!(size_of::<FrmSize>(), 44);
        assert_eq!(size_of::<Format>(), if wide { 208 } else { 204 });
        assert_eq!(size_of::<RequestBuffers>(), 20);
        assert_eq!(size_of::<Buffer>(), if wide { 88 } else { 80 });
        assert_eq!(size_of::<QueryCtrl>(), 68);
        assert_eq!(size_of::<QueryMenu>(), 44);
    }
}

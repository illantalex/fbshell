//! Linux framebuffer (/dev/fbN): mapped once, frames copied in from a `Canvas`.

use crate::canvas::Canvas;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::ptr;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
struct VarScreenInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
struct FixScreenInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

pub struct Framebuffer {
    _file: File,
    map: *mut u8,
    len: usize,
    pub width: usize,
    pub height: usize,
    stride: usize,
    bytes: usize,
    origin: usize,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    row: Vec<u8>,
    /// the canvas's own format, 0x00RRGGBB: rows are copied as they are
    same: bool,
}

fn ioctl<T>(file: &File, req: libc::c_ulong, arg: &mut T) -> io::Result<()> {
    if unsafe { libc::ioctl(file.as_raw_fd(), req as _, arg as *mut T) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Framebuffer {
    pub fn open(path: &str) -> io::Result<Framebuffer> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut var = VarScreenInfo::default();
        ioctl(&file, FBIOGET_VSCREENINFO, &mut var)?;
        let mut fix: FixScreenInfo = unsafe { std::mem::zeroed() };
        ioctl(&file, FBIOGET_FSCREENINFO, &mut fix)?;
        let bytes = match var.bits_per_pixel {
            16 | 24 | 32 => var.bits_per_pixel as usize / 8,
            bpp => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("{path}: {bpp} bits per pixel"),
                ))
            }
        };
        let len = fix.smem_len as usize;
        let map = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let stride = fix.line_length as usize;
        let width = var.xres as usize;
        Ok(Framebuffer {
            _file: file,
            map: map as *mut u8,
            len,
            width,
            height: var.yres as usize,
            stride,
            bytes,
            origin: var.yoffset as usize * stride + var.xoffset as usize * bytes,
            red: var.red,
            green: var.green,
            blue: var.blue,
            row: vec![0; width * bytes],
            same: bytes == 4
                && [(var.red, 16), (var.green, 8), (var.blue, 0)].iter().all(|(f, o)| f.offset == *o && f.length == 8)
                && cfg!(target_endian = "little"),
        })
    }

    fn pixel(&self, rgb: u32) -> u32 {
        let field = |v: u32, f: Bitfield| (v >> (8 - f.length.min(8))) << f.offset;
        field(rgb >> 16 & 0xff, self.red)
            | field(rgb >> 8 & 0xff, self.green)
            | field(rgb & 0xff, self.blue)
    }

    /// Copy rows `y0..y1` of the canvas (the same size as the screen) to the screen.
    pub fn present(&mut self, canvas: &Canvas, y0: usize, y1: usize) {
        for y in y0..y1.min(self.height) {
            let src = &canvas.px[y * canvas.w..][..self.width];
            let off = self.origin + y * self.stride;
            if off + self.row.len() > self.len {
                break;
            }
            if self.same {
                unsafe { ptr::copy_nonoverlapping(src.as_ptr() as *const u8, self.map.add(off), self.row.len()) };
                continue;
            }
            for (x, &rgb) in src.iter().enumerate() {
                let v = self.pixel(rgb).to_le_bytes();
                self.row[x * self.bytes..][..self.bytes].copy_from_slice(&v[..self.bytes]);
            }
            unsafe { ptr::copy_nonoverlapping(self.row.as_ptr(), self.map.add(off), self.row.len()) };
        }
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.map as *mut libc::c_void, self.len) };
    }
}

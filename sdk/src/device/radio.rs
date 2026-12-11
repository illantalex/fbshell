//! FM tuner through V4L2 (/dev/radio0): frequency, hardware seek, signal, volume.
//!
//! Many drivers power the tuner only while the device is open, so keep the `Radio` for as
//! long as it should play.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;

const V4L2_TUNER_RADIO: u32 = 1;
const V4L2_TUNER_CAP_LOW: u32 = 0x0001;
const V4L2_TUNER_SUB_STEREO: u32 = 0x0002;
const V4L2_CID_AUDIO_VOLUME: u32 = 0x0098_0905;
const V4L2_CID_AUDIO_MUTE: u32 = 0x0098_0909;

#[repr(C)]
#[derive(Default)]
struct Tuner {
    index: u32,
    name: [u8; 32],
    kind: u32,
    capability: u32,
    rangelow: u32,
    rangehigh: u32,
    rxsubchans: u32,
    audmode: u32,
    signal: i32,
    afc: i32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
struct Frequency {
    tuner: u32,
    kind: u32,
    frequency: u32,
    reserved: [u32; 8],
}

#[repr(C)]
#[derive(Default)]
struct HwFreqSeek {
    tuner: u32,
    kind: u32,
    seek_upward: u32,
    wrap_around: u32,
    spacing: u32,
    rangelow: u32,
    rangehigh: u32,
    reserved: [u32; 5],
}

#[repr(C)]
#[derive(Default)]
struct Control {
    id: u32,
    value: i32,
}

const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
    (dir << 30 | (size as u32) << 16 | (b'V' as u32) << 8 | nr) as libc::c_ulong
}
const WR: u32 = 3;
const W: u32 = 1;
const VIDIOC_S_CTRL: libc::c_ulong = ioc(WR, 28, std::mem::size_of::<Control>());
const VIDIOC_G_TUNER: libc::c_ulong = ioc(WR, 29, std::mem::size_of::<Tuner>());
const VIDIOC_G_FREQUENCY: libc::c_ulong = ioc(WR, 56, std::mem::size_of::<Frequency>());
const VIDIOC_S_FREQUENCY: libc::c_ulong = ioc(W, 57, std::mem::size_of::<Frequency>());
const VIDIOC_S_HW_FREQ_SEEK: libc::c_ulong = ioc(W, 82, std::mem::size_of::<HwFreqSeek>());

pub struct Radio {
    file: File,
    /// frequency units per MHz: 16000 (62.5 Hz units) or 16 (62.5 kHz)
    per_mhz: f64,
    /// band edges in MHz
    pub low: f64,
    pub high: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Signal {
    /// 0..=100 %
    pub strength: u8,
    pub stereo: bool,
}

impl Radio {
    pub fn open(path: &str) -> io::Result<Radio> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut r = Radio { file, per_mhz: 16.0, low: 87.5, high: 108.0 };
        let t = r.tuner()?;
        r.per_mhz = if t.capability & V4L2_TUNER_CAP_LOW != 0 { 16000.0 } else { 16.0 };
        if t.rangehigh > t.rangelow {
            r.low = t.rangelow as f64 / r.per_mhz;
            r.high = t.rangehigh as f64 / r.per_mhz;
        }
        Ok(r)
    }

    fn ioctl<T>(&self, req: libc::c_ulong, arg: &mut T) -> io::Result<()> {
        if unsafe { libc::ioctl(self.file.as_raw_fd(), req as _, arg as *mut T) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn tuner(&self) -> io::Result<Tuner> {
        let mut t = Tuner::default();
        self.ioctl(VIDIOC_G_TUNER, &mut t)?;
        Ok(t)
    }

    pub fn signal(&self) -> Signal {
        match self.tuner() {
            Ok(t) => Signal {
                strength: (t.signal.clamp(0, 65535) as u32 * 100 / 65535) as u8,
                stereo: t.rxsubchans & V4L2_TUNER_SUB_STEREO != 0,
            },
            Err(_) => Signal::default(),
        }
    }

    /// Frequency in MHz.
    pub fn frequency(&self) -> io::Result<f64> {
        let mut f = Frequency { kind: V4L2_TUNER_RADIO, ..Default::default() };
        self.ioctl(VIDIOC_G_FREQUENCY, &mut f)?;
        Ok(f.frequency as f64 / self.per_mhz)
    }

    pub fn tune(&self, mhz: f64) -> io::Result<()> {
        let mhz = mhz.clamp(self.low, self.high);
        let mut f = Frequency {
            kind: V4L2_TUNER_RADIO,
            frequency: (mhz * self.per_mhz).round() as u32,
            ..Default::default()
        };
        self.ioctl(VIDIOC_S_FREQUENCY, &mut f)
    }

    /// Search up or down for the next station (wrapping at the band edge); blocks until
    /// the tuner stops.
    pub fn seek(&self, up: bool) -> io::Result<()> {
        let mut s = HwFreqSeek {
            kind: V4L2_TUNER_RADIO,
            seek_upward: up as u32,
            wrap_around: 1,
            ..Default::default()
        };
        self.ioctl(VIDIOC_S_HW_FREQ_SEEK, &mut s)
    }

    fn set_ctrl(&self, id: u32, value: i32) -> io::Result<()> {
        let mut c = Control { id, value };
        self.ioctl(VIDIOC_S_CTRL, &mut c)
    }

    pub fn set_muted(&self, muted: bool) -> io::Result<()> {
        self.set_ctrl(V4L2_CID_AUDIO_MUTE, muted as i32)
    }

    /// The tuner's own volume (driver range; 0..=15 on the Si470x).
    pub fn set_volume(&self, v: i32) -> io::Result<()> {
        self.set_ctrl(V4L2_CID_AUDIO_VOLUME, v)
    }
}

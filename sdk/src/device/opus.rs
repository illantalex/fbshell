//! Opus in Ogg files (`.opus`), through the system's libopus, which is loaded when it is first
//! needed: without it, [`available`] says so and nothing else changes.

use std::ffi::{c_int, c_void, CStr};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::OnceLock;

const SET_BITRATE: c_int = 4002;
const SET_COMPLEXITY: c_int = 4010;
const GET_LOOKAHEAD: c_int = 4027;
/// Of 0 to 10. 48 kHz takes 21% of an ARM926 at 208 MHz; 5 would take 30%.
const COMPLEXITY: c_int = 3;
const APP_VOIP: c_int = 2048;
const APP_LOWDELAY: c_int = 2051;
/// The rates libopus takes and gives
const RATES: [u32; 5] = [8000, 12000, 16000, 24000, 48000];
/// The longest packet, 120 ms, in samples at 48 kHz
const LONGEST: usize = 5760;
/// A page is written once it holds this many packets (of 20 ms)
const PACKETS: usize = 50;

type Create = unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void;
type Encode = unsafe extern "C" fn(*mut c_void, *const i16, c_int, *mut u8, i32) -> i32;
type Ctl = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type Destroy = unsafe extern "C" fn(*mut c_void);
type CreateDecoder = unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut c_void;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut i16, c_int, c_int) -> c_int;

struct Lib {
    create: Create,
    encode: Encode,
    ctl: Ctl,
    destroy: Destroy,
    create_decoder: CreateDecoder,
    decode: Decode,
    destroy_decoder: Destroy,
}

fn lib() -> Option<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    // The types are those of opus.h
    LIB.get_or_init(|| unsafe {
        let h = libc::dlopen(c"libopus.so.0".as_ptr(), libc::RTLD_NOW);
        if h.is_null() {
            return None;
        }
        let sym = |name: &CStr| Some(libc::dlsym(h, name.as_ptr())).filter(|p| !p.is_null());
        Some(Lib {
            create: std::mem::transmute::<*mut c_void, Create>(sym(c"opus_encoder_create")?),
            encode: std::mem::transmute::<*mut c_void, Encode>(sym(c"opus_encode")?),
            ctl: std::mem::transmute::<*mut c_void, Ctl>(sym(c"opus_encoder_ctl")?),
            destroy: std::mem::transmute::<*mut c_void, Destroy>(sym(c"opus_encoder_destroy")?),
            create_decoder: std::mem::transmute::<*mut c_void, CreateDecoder>(sym(c"opus_decoder_create")?),
            decode: std::mem::transmute::<*mut c_void, Decode>(sym(c"opus_decode")?),
            destroy_decoder: std::mem::transmute::<*mut c_void, Destroy>(sym(c"opus_decoder_destroy")?),
        })
    })
    .as_ref()
}

/// libopus is installed.
pub fn available() -> bool {
    lib().is_some()
}

/// The bit rate recordings are made with.
pub fn bitrate(rate: u32, channels: u16) -> u32 {
    let mono = match rate {
        ..=8000 => 16000,
        ..=16000 => 32000,
        _ => 64000,
    };
    // the two channels of a stereo sound have much in common
    if channels == 2 {
        mono * 3 / 2
    } else {
        mono
    }
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

struct Encoder {
    lib: &'static Lib,
    state: *mut c_void,
    channels: u16,
}

// The state is only used through &mut
unsafe impl Send for Encoder {}

impl Encoder {
    fn new(rate: u32, channels: u16) -> io::Result<Encoder> {
        let lib = lib().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "libopus is not installed"))?;
        // Above telephone quality the mode without the speech model: on an ARM926 it takes half
        // the time, and it does not care what the sound is.
        let app = if rate <= 8000 { APP_VOIP } else { APP_LOWDELAY };
        let mut error: c_int = 0;
        let state = unsafe { (lib.create)(rate as i32, channels as c_int, app, &mut error) };
        if state.is_null() || error != 0 {
            return Err(invalid("libopus does not take this rate"));
        }
        unsafe {
            (lib.ctl)(state, SET_BITRATE, bitrate(rate, channels) as c_int);
            (lib.ctl)(state, SET_COMPLEXITY, COMPLEXITY);
        }
        Ok(Encoder { lib, state, channels })
    }

    fn lookahead(&self) -> u32 {
        let mut v: i32 = 0;
        unsafe { (self.lib.ctl)(self.state, GET_LOOKAHEAD, &mut v as *mut i32) };
        v.max(0) as u32
    }

    fn encode(&mut self, frame: &[i16]) -> io::Result<Vec<u8>> {
        let mut out = vec![0u8; 1500];
        let samples = frame.len() / self.channels as usize;
        let n = unsafe {
            (self.lib.encode)(self.state, frame.as_ptr(), samples as c_int, out.as_mut_ptr(), out.len() as i32)
        };
        if n < 0 {
            return Err(invalid("libopus cannot encode this"));
        }
        out.truncate(n as usize);
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { (self.lib.destroy)(self.state) }
    }
}

/// Ogg's CRC-32: polynomial 0x04c11db7, not reflected, starting at 0
fn crc(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = (i as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04c1_1db7 } else { c << 1 };
                bit += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    bytes.iter().fold(0, |c, b| (c << 8) ^ TABLE[((c >> 24) as u8 ^ b) as usize])
}

const FIRST: u8 = 2;
const LAST: u8 = 4;

/// Ogg pages of whole packets
struct Pages<W: Write> {
    out: W,
    serial: u32,
    number: u32,
    lacing: Vec<u8>,
    data: Vec<u8>,
    packets: usize,
}

impl<W: Write> Pages<W> {
    /// Whether the page has to be written before this packet
    fn full(&self, packet: &[u8]) -> bool {
        self.packets >= PACKETS || self.lacing.len() + packet.len() / 255 + 1 > 255
    }

    fn add(&mut self, packet: &[u8]) {
        self.lacing.extend(std::iter::repeat_n(255, packet.len() / 255));
        self.lacing.push((packet.len() % 255) as u8);
        self.data.extend_from_slice(packet);
        self.packets += 1;
    }

    /// `position`: where the last packet ends, in samples at 48 kHz
    fn write(&mut self, flags: u8, position: u64) -> io::Result<()> {
        let mut p = Vec::with_capacity(27 + self.lacing.len() + self.data.len());
        p.extend_from_slice(b"OggS\0");
        p.push(flags);
        p.extend_from_slice(&position.to_le_bytes());
        p.extend_from_slice(&self.serial.to_le_bytes());
        p.extend_from_slice(&self.number.to_le_bytes());
        p.extend_from_slice(&[0; 4]);
        p.push(self.lacing.len() as u8);
        p.append(&mut self.lacing);
        p.append(&mut self.data);
        let c = crc(&p);
        p[22..26].copy_from_slice(&c.to_le_bytes());
        self.packets = 0;
        self.number += 1;
        self.out.write_all(&p)
    }
}

/// Encodes samples (of two channels: left, right, ...) into an Ogg Opus stream, a page a second. What is written is playable
/// at any time.
pub struct Writer<W: Write> {
    pages: Pages<W>,
    encoder: Encoder,
    rate: u32,
    channels: u16,
    /// samples of a packet, of all channels
    frame: usize,
    rest: Vec<i16>,
    /// samples taken and in packets, of each channel
    taken: u64,
    encoded: u64,
    lookahead: u32,
}

impl<W: Write> Writer<W> {
    /// `channels`: 1 or 2
    pub fn new(out: W, rate: u32, channels: u16) -> io::Result<Writer<W>> {
        let encoder = Encoder::new(rate, channels)?;
        let lookahead = encoder.lookahead();
        let serial = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_secs() as u32 ^ d.subsec_nanos());
        let mut pages = Pages { out, serial, number: 0, lacing: Vec::new(), data: Vec::new(), packets: 0 };
        let mut head = b"OpusHead\x01".to_vec();
        head.push(channels as u8);
        head.extend_from_slice(&((lookahead * (48000 / rate)) as u16).to_le_bytes());
        head.extend_from_slice(&rate.to_le_bytes());
        head.extend_from_slice(&[0; 3]); // no gain, one stream
        pages.add(&head);
        pages.write(FIRST, 0)?;
        let vendor = b"fbshell";
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes());
        pages.add(&tags);
        pages.write(0, 0)?;
        let frame = rate as usize / 50 * channels as usize;
        Ok(Writer { pages, encoder, rate, channels, frame, rest: Vec::new(), taken: 0, encoded: 0, lookahead })
    }

    fn packet(&mut self, samples: &[i16]) -> io::Result<()> {
        let p = self.encoder.encode(samples)?;
        if self.pages.full(&p) {
            self.pages.write(0, self.encoded * (48000 / self.rate) as u64)?;
        }
        self.pages.add(&p);
        self.encoded += samples.len() as u64 / self.channels as u64;
        Ok(())
    }

    pub fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        self.taken += samples.len() as u64 / self.channels as u64;
        self.rest.extend_from_slice(samples);
        let rest = std::mem::take(&mut self.rest);
        let mut frames = rest.chunks_exact(self.frame);
        for f in &mut frames {
            self.packet(f)?;
        }
        self.rest.extend_from_slice(frames.remainder());
        Ok(())
    }

    /// Encode what is left, and end the stream where the samples ended.
    pub fn finish(mut self) -> io::Result<W> {
        let end = self.taken + self.lookahead as u64;
        let mut rest = std::mem::take(&mut self.rest);
        while self.encoded < end {
            rest.resize(self.frame, 0);
            self.packet(&rest)?;
            rest.clear();
        }
        self.pages.write(LAST, end * (48000 / self.rate) as u64)?;
        Ok(self.pages.out)
    }
}

struct Head {
    channels: u8,
    /// samples at 48 kHz to leave out at the start
    skip: u16,
    /// of the original sound
    rate: u32,
}

fn head(packet: &[u8]) -> Option<Head> {
    if packet.len() < 19 || &packet[..8] != b"OpusHead" || packet[8] >> 4 != 0 || packet[18] != 0 {
        return None;
    }
    Some(Head {
        channels: packet[9],
        skip: u16::from_le_bytes([packet[10], packet[11]]),
        rate: u32::from_le_bytes([packet[12], packet[13], packet[14], packet[15]]),
    })
}

/// The packets of an Ogg stream
struct Packets<R: Read> {
    input: R,
    lacing: Vec<u8>,
    next: usize,
}

impl<R: Read> Packets<R> {
    fn new(input: R) -> Packets<R> {
        Packets { input, lacing: Vec::new(), next: 0 }
    }

    /// None at the end, also at a cut-off page
    fn packet(&mut self) -> Option<Vec<u8>> {
        let mut p = Vec::new();
        loop {
            while self.next == self.lacing.len() {
                let mut h = [0u8; 27];
                self.input.read_exact(&mut h).ok()?;
                if &h[..5] != b"OggS\0" {
                    return None;
                }
                self.lacing.resize(h[26] as usize, 0);
                self.input.read_exact(&mut self.lacing).ok()?;
                self.next = 0;
            }
            let n = self.lacing[self.next] as usize;
            self.next += 1;
            let at = p.len();
            p.resize(at + n, 0);
            self.input.read_exact(&mut p[at..]).ok()?;
            if n < 255 {
                return Some(p);
            }
        }
    }
}

/// Where the last page of the file ends, in samples at 48 kHz
fn end(f: &mut File) -> Option<u64> {
    let size = f.seek(SeekFrom::End(0)).ok()?;
    // a page is at most 65307 bytes long
    let len = size.min(2 * 65307);
    f.seek(SeekFrom::Start(size - len)).ok()?;
    let mut b = Vec::new();
    f.take(len).read_to_end(&mut b).ok()?;
    (0..b.len().saturating_sub(26)).rev().find_map(|i| {
        if &b[i..i + 5] != b"OggS\0" {
            return None;
        }
        let position = u64::from_le_bytes(b[i + 6..i + 14].try_into().ok()?);
        (position != u64::MAX).then_some(position) // no packet ends on it
    })
}

/// Rate, channels and samples at 48 kHz of an Ogg Opus file; None if it is something else.
pub fn info(path: &Path) -> Option<(u32, u16, u64)> {
    let mut f = File::open(path).ok()?;
    let h = head(&Packets::new(&f).packet()?)?;
    let end = end(&mut f)?;
    Some((h.rate, h.channels as u16, end.saturating_sub(h.skip as u64)))
}

/// Decodes an Ogg Opus file to samples, of two channels: left, right, ...
pub struct Reader {
    packets: Packets<BufReader<File>>,
    lib: &'static Lib,
    state: *mut c_void,
    pub rate: u32,
    pub channels: u16,
    skip: usize,
    left: u64,
}

// The state is only used through &mut
unsafe impl Send for Reader {}

impl Reader {
    pub fn open(path: &Path) -> io::Result<Reader> {
        let (_, _, samples) = info(path).ok_or_else(|| invalid("not an Opus file"))?;
        let lib = lib().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "libopus is not installed"))?;
        let mut packets = Packets::new(BufReader::new(File::open(path)?));
        let h = packets.packet().as_deref().and_then(head).ok_or_else(|| invalid("not an Opus file"))?;
        packets.packet().ok_or_else(|| invalid("nothing in the file"))?; // the tags
        let rate = if RATES.contains(&h.rate) { h.rate } else { 48000 };
        let mut error: c_int = 0;
        let channels = if h.channels == 2 { 2 } else { 1 };
        let state = unsafe { (lib.create_decoder)(rate as i32, channels as c_int, &mut error) };
        if state.is_null() || error != 0 {
            return Err(invalid("libopus cannot decode this"));
        }
        let step = 48000 / rate;
        Ok(Reader { packets, lib, state, rate, channels, skip: (h.skip as u32 / step) as usize, left: samples / step as u64 })
    }

    /// The next samples; None at the end.
    pub fn read(&mut self) -> Option<Vec<i16>> {
        let ch = self.channels as usize;
        let mut out = vec![0i16; LONGEST * ch];
        while self.left > 0 {
            let p = self.packets.packet()?;
            let n = unsafe {
                (self.lib.decode)(self.state, p.as_ptr(), p.len() as i32, out.as_mut_ptr(), LONGEST as c_int, 0)
            };
            let n = n.max(0) as usize; // a damaged packet: go on with the next
            let from = self.skip.min(n);
            self.skip -= from;
            let len = ((n - from) as u64).min(self.left) as usize;
            self.left -= len as u64;
            if len > 0 {
                return Some(out[from * ch..(from + len) * ch].to_vec());
            }
        }
        None
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { (self.lib.destroy_decoder)(self.state) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum() {
        // CRC-32/MPEG-2's check value is for start value ~0; this is the one for 0
        assert_eq!(crc(b"123456789"), 0x89a1_897f);
    }

    #[test]
    fn pages_hold_whole_packets() {
        let mut p = Pages { out: Vec::new(), serial: 7, number: 0, lacing: Vec::new(), data: Vec::new(), packets: 0 };
        let sent: Vec<Vec<u8>> = [3usize, 255, 0, 700, 254].iter().map(|n| vec![*n as u8; *n]).collect();
        for s in &sent[..3] {
            p.add(s);
        }
        p.write(FIRST, 1).unwrap();
        for s in &sent[3..] {
            p.add(s);
        }
        p.write(LAST, 2).unwrap();
        let mut r = Packets::new(&p.out[..]);
        for s in &sent {
            assert_eq!(r.packet().as_ref(), Some(s));
        }
        assert_eq!(r.packet(), None);
        // cut off in the last packet: the ones before are still there
        let mut r = Packets::new(&p.out[..p.out.len() - 1]);
        assert_eq!(std::iter::from_fn(|| r.packet()).count(), 4);
    }

    /// The channels stay apart, and in their order
    #[test]
    fn stereo() {
        if !available() {
            return;
        }
        let path = std::env::temp_dir().join(format!("fbshell-{}-stereo.opus", std::process::id()));
        // left: a tone, right: silence
        let sound: Vec<i16> = (0..48000)
            .flat_map(|i| [((i as f32 / 48000.0 * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16, 0])
            .collect();
        let mut w = Writer::new(File::create(&path).unwrap(), 48000, 2).unwrap();
        for part in sound.chunks(778) {
            w.write(part).unwrap();
        }
        w.finish().unwrap();
        let i = info(&path);
        let mut r = Reader::open(&path).unwrap();
        let back: Vec<i16> = std::iter::from_fn(|| r.read()).flatten().collect();
        std::fs::remove_file(&path).unwrap();
        assert_eq!((i, r.channels, back.len()), (Some((48000, 2, 48000)), 2, sound.len()));
        let level = |n: usize| back.iter().skip(n).step_by(2).map(|x| (*x as f64).powi(2)).sum::<f64>() / 48000.0;
        assert!((level(0).sqrt() - 5657.0).abs() < 600.0 && level(1).sqrt() < 300.0);
    }

    /// A tone through the encoder and back, at the same place and as long as before
    #[test]
    fn there_and_back() {
        if !available() {
            eprintln!("skipped: no libopus");
            return;
        }
        for rate in [8000u32, 16000, 48000] {
            let path = std::env::temp_dir().join(format!("fbshell-{}-{rate}.opus", std::process::id()));
            let count = rate as usize * 5 / 2 + 123;
            let tone: Vec<i16> = (0..count)
                .map(|i| {
                    let t = i as f32 / rate as f32;
                    // on from 1 s to 2 s
                    if (1.0..2.0).contains(&t) { ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16 } else { 0 }
                })
                .collect();
            let mut w = Writer::new(File::create(&path).unwrap(), rate, 1).unwrap();
            for part in tone.chunks(777) {
                w.write(part).unwrap();
            }
            drop(w.finish().unwrap());
            let size = std::fs::metadata(&path).unwrap().len();
            let i = info(&path);
            let mut r = Reader::open(&path).unwrap();
            let back: Vec<i16> = std::iter::from_fn(|| r.read()).flatten().collect();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(i, Some((rate, 1, count as u64 * (48000 / rate) as u64)));
            assert_eq!(back.len(), count);
            assert!(size < count as u64 * 2 / 5, "{size} bytes");
            let level = |s: &[i16]| (s.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / s.len() as f64).sqrt();
            let at = |t: f32| (t * rate as f32) as usize;
            assert!((level(&back[at(1.1)..at(1.9)]) - 5657.0).abs() < 600.0);
            // the tone starts and ends where it did, to 10 ms
            assert!(level(&back[at(0.5)..at(0.98)]) < 100.0 && level(&back[at(2.05)..]) < 100.0);
            let start = back.iter().position(|x| x.unsigned_abs() > 3000).unwrap();
            assert!(start.abs_diff(at(1.0)) < at(0.01), "starts at {start}");
        }
    }
}

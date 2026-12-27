//! Recording and playing WAV files, through `arecord` and `aplay` (alsa-utils).

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Of these, the ones a card has are offered for recordings.
const RATES: &[u32] = &[8000, 16000, 48000];
const HEADER: usize = 44;

/// The range in `arecord --dump-hw-params`: "RATE: 8000" or "RATE: [8000 48000]".
fn rate_range(text: &str) -> Option<(u32, u32)> {
    let line = text.lines().find_map(|l| l.trim().strip_prefix("RATE:"))?;
    let v: Vec<u32> =
        line.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
    Some((*v.first()?, *v.last()?))
}

/// The sample rates to offer for recordings from `card`, lowest first; empty if it cannot
/// record. Opens the device for a moment.
pub fn capture_rates(card: u32) -> Vec<u32> {
    let out = Command::new("arecord")
        .args(["-D", &format!("hw:{card},0"), "--dump-hw-params", "-d", "1", "-t", "raw", "/dev/null"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output();
    let Ok(out) = out else { return Vec::new() };
    let Some((min, max)) = rate_range(&String::from_utf8_lossy(&out.stderr)) else { return Vec::new() };
    let v: Vec<u32> = RATES.iter().copied().filter(|r| (min..=max).contains(r)).collect();
    if v.is_empty() {
        vec![max]
    } else {
        v
    }
}

fn wav_header(rate: u32, data: u32) -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&data.saturating_add(36).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

/// What a WAV file holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavInfo {
    pub rate: u32,
    pub channels: u16,
    pub seconds: f32,
}

/// Read a PCM WAV file's header; None if it is something else.
pub fn wav_info(path: &Path) -> Option<WavInfo> {
    let mut f = File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let mut riff = [0u8; 12];
    f.read_exact(&mut riff).ok()?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return None;
    }
    let (mut rate, mut channels, mut per_sec) = (0, 0, 0);
    loop {
        let mut c = [0u8; 8];
        f.read_exact(&mut c).ok()?;
        let len = u32::from_le_bytes([c[4], c[5], c[6], c[7]]) as u64;
        if &c[0..4] == b"fmt " && len >= 16 {
            let mut b = [0u8; 16];
            f.read_exact(&mut b).ok()?;
            channels = u16::from_le_bytes([b[2], b[3]]);
            rate = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
            per_sec = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
            f.seek(SeekFrom::Current((len - 16 + (len & 1)) as i64)).ok()?;
        } else if &c[0..4] == b"data" {
            let left = size - f.stream_position().ok()?.min(size);
            return (per_sec > 0)
                .then(|| WavInfo { rate, channels, seconds: len.min(left) as f32 / per_sec as f32 });
        } else {
            f.seek(SeekFrom::Current((len + (len & 1)) as i64)).ok()?;
        }
    }
}

/// How a recording is made.
#[derive(Clone, Debug, Default)]
pub struct Recording {
    pub card: u32,
    pub rate: u32,
    /// commands (`/bin/sh -c`) before and after, for phones whose microphone has to be
    /// switched on
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    running: AtomicBool,
    bytes: AtomicU32,
    /// the loudest sample since it was last asked for
    peak: AtomicU32,
    error: Mutex<Option<String>>,
}

/// A recording into a WAV file, in the background. The file is valid at any time, at most a
/// few seconds behind. Dropping it stops the recording and waits until the file is complete.
pub struct Recorder {
    pub path: PathBuf,
    rate: u32,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

fn shell(command: &Option<String>) -> Result<(), String> {
    let Some(c) = command else { return Ok(()) };
    match Command::new("/bin/sh").args(["-c", c]).stdin(Stdio::null()).output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stderr).into_owned() + &String::from_utf8_lossy(&o.stdout);
            Err(text.lines().next().filter(|l| !l.is_empty()).map_or(format!("{c} failed"), str::to_string))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Copy samples from `input` to `file` until the end or `stop`, the header kept up to date.
fn copy(input: &mut impl Read, file: &mut File, rate: u32, s: &Shared, mut stop: impl FnMut()) -> io::Result<()> {
    let mut buf = vec![0u8; 4096];
    let (mut data, mut have) = (0u32, 0usize);
    let mut stopping = false;
    let mut saved = Instant::now();
    loop {
        if !stopping && s.stop.load(Ordering::Relaxed) {
            stopping = true;
            stop(); // the rest still comes, then the end
        }
        let n = input.read(&mut buf[have..])?;
        if n == 0 {
            break;
        }
        have += n;
        let whole = have & !1;
        // a WAV file ends at 4 GB
        if data > u32::MAX - 36 - buf.len() as u32 {
            s.stop.store(true, Ordering::Relaxed);
            have = 0;
            continue;
        }
        let peak =
            buf[..whole].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs() as u32).max();
        s.peak.fetch_max(peak.unwrap_or(0), Ordering::Relaxed);
        file.write_all(&buf[..whole])?;
        buf.copy_within(whole..have, 0);
        have -= whole;
        data += whole as u32;
        s.bytes.store(data, Ordering::Relaxed);
        s.running.store(true, Ordering::Relaxed);
        if saved.elapsed() > Duration::from_secs(5) {
            update(file, rate, data)?;
            saved = Instant::now();
        }
    }
    update(file, rate, data)?;
    file.sync_all()
}

fn update(file: &mut File, rate: u32, data: u32) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&wav_header(rate, data))?;
    file.seek(SeekFrom::End(0)).map(|_| ())
}

fn record(r: &Recording, file: &mut File, s: &Shared) -> Result<(), String> {
    shell(&r.before)?;
    if s.stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    // a second of buffer: writes to a memory card can take a while
    let mut child = Command::new("arecord")
        .args(["-q", "-D", &format!("plughw:{},0", r.card), "-t", "raw", "-f", "S16_LE", "-c", "1"])
        .args(["-r", &r.rate.to_string(), "--buffer-time=1000000", "--period-time=50000"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("arecord: {e}"))?;
    let mut out = child.stdout.take().ok_or("arecord: no output")?;
    let pid = child.id() as i32;
    let copied = copy(&mut out, file, r.rate, s, || unsafe {
        libc::kill(pid, libc::SIGTERM);
    });
    if copied.is_err() {
        let _ = child.kill();
    }
    drop(out);
    let end = child.wait_with_output().map_err(|e| e.to_string())?;
    copied.map_err(|e| format!("not saved: {e}"))?;
    if s.stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    // it ended by itself: arecord says why in its last line
    let text = String::from_utf8_lossy(&end.stderr).into_owned();
    Err(reason(&text))
}

/// The last line without "arecord: function:line: " in front
fn reason(text: &str) -> String {
    let line = text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("the recording ended");
    match line.strip_prefix("arecord: ").and_then(|l| l.split_once(": ")) {
        Some((_, rest)) => rest.to_string(),
        None => line.to_string(),
    }
}

impl Recorder {
    pub fn start(path: &Path, r: Recording) -> io::Result<Recorder> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let mut file = File::options().write(true).create_new(true).open(path)?;
        file.write_all(&wav_header(r.rate, 0))?;
        let shared = Arc::new(Shared::default());
        let (s, p, rate) = (shared.clone(), path.to_path_buf(), r.rate);
        let thread = std::thread::spawn(move || {
            let mut result = record(&r, &mut file, &s);
            if let Err(e) = shell(&r.after) {
                result = result.and(Err(e));
            }
            drop(file);
            if s.bytes.load(Ordering::Relaxed) == 0 {
                let _ = fs::remove_file(&p); // nothing in it
            }
            *s.error.lock().unwrap() = result.err();
        });
        Ok(Recorder { path: path.into(), rate, shared, thread: Some(thread) })
    }

    /// End the recording; it is complete once [`Recorder::finished`].
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.shared.stop.load(Ordering::Relaxed)
    }

    /// Sound is coming in (before that, the microphone is being switched on).
    pub fn running(&self) -> bool {
        self.shared.running.load(Ordering::Relaxed)
    }

    pub fn finished(&self) -> bool {
        self.thread.as_ref().map_or(true, |t| t.is_finished())
    }

    /// Why it ended by itself or failed.
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().clone()
    }

    pub fn seconds(&self) -> f32 {
        self.shared.bytes.load(Ordering::Relaxed) as f32 / (2 * self.rate) as f32
    }

    /// The level since the last call: 0 (silence, -60 dB) to 1 (full scale).
    pub fn level(&self) -> f32 {
        let peak = self.shared.peak.swap(0, Ordering::Relaxed) as f32 / 32768.0;
        (1.0 + peak.max(1e-6).log10() / 3.0).clamp(0.0, 1.0)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A WAV file playing on the default sound device; dropping it stops it.
pub struct Playing {
    child: Child,
    since: Instant,
}

impl Playing {
    pub fn start(path: &Path) -> io::Result<Playing> {
        let child = Command::new("aplay")
            .arg("-q")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Playing { child, since: Instant::now() })
    }

    pub fn seconds(&self) -> f32 {
        self.since.elapsed().as_secs_f32()
    }

    pub fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_from_arecord() {
        assert_eq!(rate_range("ACCESS:  RW_INTERLEAVED\nRATE: 8000\nPERIOD_TIME: 1"), Some((8000, 8000)));
        assert_eq!(rate_range("RATE: [8000 48000]\n"), Some((8000, 48000)));
        assert_eq!(rate_range("arecord: main:850: audio open error\n"), None);
    }

    #[test]
    fn reasons() {
        assert_eq!(reason("x\narecord: main:850: audio open error: No such device\n"), "audio open error: No such device");
        assert_eq!(reason(""), "the recording ended");
    }

    /// Hands out odd-sized pieces, as a pipe may.
    struct Pieces(Vec<u8>);
    impl Read for Pieces {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(b.len()).min(333);
            b[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            Ok(n)
        }
    }

    #[test]
    fn copies_into_a_valid_file() {
        let path = std::env::temp_dir().join(format!("fbshell-sound-{}.wav", std::process::id()));
        let samples: Vec<u8> = (0..16000i32).flat_map(|i| ((i % 2000 - 1000) as i16).to_le_bytes()).collect();
        let s = Shared::default();
        let mut f = File::create(&path).unwrap();
        f.write_all(&wav_header(16000, 0)).unwrap();
        copy(&mut Pieces(samples.clone()), &mut f, 16000, &s, || ()).unwrap();
        let bytes = fs::read(&path).unwrap();
        let info = wav_info(&path);
        fs::remove_file(&path).unwrap();
        assert_eq!(&bytes[HEADER..], &samples[..]);
        assert_eq!(info, Some(WavInfo { rate: 16000, channels: 1, seconds: 1.0 }));
        assert_eq!(s.peak.load(Ordering::Relaxed), 1000);
    }

    #[test]
    fn a_failing_command_says_why() {
        assert_eq!(shell(&Some("echo no modem >&2; false".into())), Err("no modem".into()));
        assert_eq!(shell(&Some("true".into())), Ok(()));
        assert_eq!(shell(&None), Ok(()));
    }
}

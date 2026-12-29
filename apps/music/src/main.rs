//! Music player: MP3 through mpg123's remote mode (pause, position). See the SDK's player.

use fbshell_sdk::device::bluetooth;
use fbshell_sdk::player::{self, Output, Playback};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Position {
    sec: f32,
    total: f32,
    ended: bool,
}

struct Mpg123 {
    child: Child,
    control: ChildStdin,
    /// samples in a second, the unit of mpg123's position
    rate: f32,
    pos: Arc<Mutex<Position>>,
    paused: bool,
}

fn start(path: &Path, output: Output, from: f32) -> std::io::Result<Mpg123> {
    let rate = mpeg_rate(path);
    let mut cmd = Command::new("mpg123");
    if output == Output::Headphones {
        bluetooth::prioritize(&mut cmd);
        cmd.args(["-o", "alsa", "-a", &bluetooth::device()]);
    }
    let mut child = cmd.arg("-R").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let (control, out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let pos = Arc::new(Mutex::new(Position::default()));
    let mut player = Mpg123 { child, control, rate: rate.unwrap_or(44100) as f32, pos: pos.clone(), paused: false };
    // no word for each frame: position() asks
    writeln!(player.control, "SILENCE")?;
    writeln!(player.control, "L {}", path.display())?;
    if from > 0.0 {
        writeln!(player.control, "J {from:.1}s")?;
    }
    let rate = player.rate;
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let mut pos = pos.lock().unwrap();
            if let Some(f) = line.strip_prefix("@SAMPLE ") {
                let v: Vec<f32> = f.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if let [at, total] = v[..] {
                    (pos.sec, pos.total) = (at / rate, total / rate);
                }
            } else if line == "@P 0" {
                pos.ended = true;
            }
        }
        pos.lock().unwrap().ended = true;
    });
    Ok(player)
}

impl Playback for Mpg123 {
    fn toggle_pause(&mut self) {
        let _ = writeln!(self.control, "P");
        self.paused = !self.paused;
    }

    fn paused(&self) -> bool {
        self.paused
    }

    fn position(&self) -> (f32, Option<f32>) {
        // the answer comes in time for the next look
        let _ = writeln!(&self.control, "SAMPLE");
        let p = self.pos.lock().unwrap();
        (p.sec, (p.total > 0.0).then_some(p.total))
    }

    fn ended(&mut self) -> bool {
        self.pos.lock().unwrap().ended || matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

impl Drop for Mpg123 {
    fn drop(&mut self) {
        let _ = writeln!(self.control, "Q");
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let _ = self.child.wait();
    }
}

/// The sample rate of an MPEG audio file, from its first frame header.
fn mpeg_rate(path: &Path) -> Option<u32> {
    let mut f = File::open(path).ok()?;
    let mut h = [0u8; 10];
    f.read_exact(&mut h).ok()?;
    let start = if h.starts_with(b"ID3") {
        10 + h[6..10].iter().fold(0u64, |n, b| n << 7 | (b & 0x7f) as u64)
    } else {
        0
    };
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(8192).read_to_end(&mut buf).ok()?;
    frame_rate(&buf)
}

fn frame_rate(data: &[u8]) -> Option<u32> {
    data.windows(3).find_map(|h| {
        let (version, layer, bitrate, rate) = (h[1] >> 3 & 3, h[1] >> 1 & 3, h[2] >> 4, h[2] >> 2 & 3);
        if h[0] != 0xff || h[1] < 0xe0 || version == 1 || layer == 0 || bitrate == 15 || rate == 3 {
            return None;
        }
        let base = [44100, 48000, 32000][rate as usize];
        Some(match version {
            3 => base,     // MPEG 1
            2 => base / 2, // MPEG 2
            _ => base / 4, // MPEG 2.5
        })
    })
}

fn main() -> std::io::Result<()> {
    player::run("Music", &["mp3", "mp2", "mp1"], start)
}

#[cfg(test)]
mod tests {
    use super::frame_rate;

    #[test]
    fn frame_rates() {
        assert_eq!(frame_rate(&[0, 0, 0xff, 0xfb, 0x90, 0]), Some(44100));
        assert_eq!(frame_rate(&[0xff, 0xfb, 0x94, 0]), Some(48000));
        assert_eq!(frame_rate(&[0xff, 0xf3, 0x90, 0]), Some(22050));
        assert_eq!(frame_rate(&[0xff, 0xff, 0xff, 0xff]), None);
    }
}

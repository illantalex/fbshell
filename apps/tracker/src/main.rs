//! Tracker: plays modules (MOD, XM, S3M, IT and others) through xmp. See the SDK's player.
//! xmp has no remote control: a pause is SIGSTOP, and a change of the output starts over.

use fbshell_sdk::device::bluetooth;
use fbshell_sdk::player::{self, Output, Playback};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const MODULES: &[&str] = &["mod", "xm", "s3m", "it", "mptm", "med", "mtm", "669", "stm"];

struct Xmp {
    child: Child,
    length: Arc<OnceLock<f32>>,
    paused: bool,
    /// time played before the last pause, and since when it plays
    played: Duration,
    since: Instant,
}

/// "Duration     : 4min25s", from what xmp says of a module
fn length(text: &str) -> Option<f32> {
    let line = text.lines().find_map(|l| l.strip_prefix("Duration"))?;
    let (min, sec) = line.trim_start_matches([' ', ':']).trim().strip_suffix('s')?.split_once("min")?;
    Some(min.parse::<f32>().ok()? * 60.0 + sec.parse::<f32>().ok()?)
}

fn start(path: &Path, output: Output, _from: f32) -> std::io::Result<Xmp> {
    let mut cmd = Command::new("xmp");
    if output == Output::Headphones {
        bluetooth::prioritize(&mut cmd);
        cmd.args(["-d", "alsa", "-f", "48000", &format!("-Dcard={}", bluetooth::device())]);
    }
    let child =
        cmd.arg("-q").arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let known = Arc::new(OnceLock::new());
    let (path, found) = (path.to_path_buf(), known.clone());
    std::thread::spawn(move || {
        let out = Command::new("xmp").arg("--load-only").arg(path).stdin(Stdio::null()).output();
        if let Some(s) = out.ok().and_then(|o| length(&String::from_utf8_lossy(&[o.stdout, o.stderr].concat()))) {
            let _ = found.set(s);
        }
    });
    Ok(Xmp { child, length: known, paused: false, played: Duration::ZERO, since: Instant::now() })
}

impl Playback for Xmp {
    fn toggle_pause(&mut self) {
        let sig = if self.paused { libc::SIGCONT } else { libc::SIGSTOP };
        unsafe { libc::kill(self.child.id() as i32, sig) };
        if self.paused {
            self.since = Instant::now();
        } else {
            self.played += self.since.elapsed();
        }
        self.paused = !self.paused;
    }

    fn paused(&self) -> bool {
        self.paused
    }

    fn position(&self) -> (f32, Option<f32>) {
        let t = self.played + if self.paused { Duration::ZERO } else { self.since.elapsed() };
        (t.as_secs_f32(), self.length.get().copied())
    }

    fn ended(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

impl Drop for Xmp {
    fn drop(&mut self) {
        let pid = self.child.id() as i32;
        unsafe {
            libc::kill(pid, libc::SIGCONT);
            libc::kill(pid, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

fn main() -> std::io::Result<()> {
    player::run("Tracker", MODULES, start)
}

#[cfg(test)]
mod tests {
    use super::length;

    #[test]
    fn duration() {
        assert_eq!(length("Channels     : 4\nDuration     : 4min25s\n"), Some(265.0));
        assert_eq!(length("Duration     : ?\n"), None);
    }
}

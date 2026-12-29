//! Music on Bluetooth headphones through BlueALSA (`bluealsa-cli`, the ALSA device "bluealsa").
//! That is no sound card, so its volume is set here and not in the mixer.
//!
//! How Bluetooth is switched on and off differs by phone: /etc/fbshell/bluetooth.conf (optional)
//! has `name = value` lines: `start` and `stop`, commands (`start` also connects the headphones
//! again), `volume_max`, the highest volume to offer, 1 to 127, `device`, the ALSA device to
//! play to instead of "bluealsa", the headphones connected last, and `manage`, a command for other
//! headphones and speakers: `manage devices` lists the paired ones as "ADDRESS connected|paired
//! NAME", `manage search` those in pairing mode as "ADDRESS NAME", and `manage pair ADDRESS PIN`,
//! `connect ADDRESS` and `forget ADDRESS` do that; what goes wrong is their last line. `card`, for
//! a sound card that can hand back what it plays: a command that passes it on to the headphones,
//! with the card's equalizer, and keeps the card itself silent. It says "playing" when it is ready
//! and runs until it gets SIGTERM.

use super::run;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const CONF: &str = "/etc/fbshell/bluetooth.conf";
/// What the last command said
const OUTPUT: &str = "/run/fbshell-bluetooth.txt";
/// What the last search found
const FOUND: &str = "/run/fbshell-bluetooth-found.txt";

fn setting(conf: &str, name: &str) -> Option<String> {
    conf.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .filter(|(n, v)| n.trim() == name && !v.trim().is_empty())
        .last()
        .map(|(_, v)| v.trim().to_string())
}

fn conf(name: &str) -> Option<String> {
    setting(&fs::read_to_string(CONF).unwrap_or_default(), name)
}

/// Whether this phone's Bluetooth can be switched on from here.
pub fn available() -> bool {
    conf("start").is_some()
}

/// The ALSA device for the headphones
pub fn device() -> String {
    conf("device").unwrap_or_else(|| "bluealsa".into())
}

/// The highest volume to offer: headphones can be very loud
pub fn volume_max() -> i64 {
    conf("volume_max").and_then(|v| v.parse().ok()).unwrap_or(127).clamp(1, 127)
}

fn names() -> Vec<String> {
    let Ok(d) = fs::read_dir("/sys/class/bluetooth") else { return Vec::new() };
    d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

/// There is a Bluetooth adapter: it is switched on.
pub fn is_on() -> bool {
    names().iter().any(|n| !n.contains(':'))
}

fn sink(pcms: &str) -> Option<&str> {
    pcms.lines().map(str::trim).filter(|l| l.ends_with("/a2dpsrc/sink")).last()
}

/// The connected headphones, for the functions below. Costs next to nothing without any
/// Bluetooth connection.
pub fn headphones() -> Option<String> {
    if !names().iter().any(|n| n.contains(':')) {
        return None;
    }
    sink(&run("bluealsa-cli", &["list-pcms"])?).map(str::to_string)
}

/// "Volume: L: 11 R: 11": one for each channel
fn parse_volumes(text: &str) -> Vec<i64> {
    text.split_whitespace().filter_map(|w| w.parse().ok()).collect()
}

fn volumes(pcm: &str) -> Vec<i64> {
    run("bluealsa-cli", &["volume", pcm]).map_or(Vec::new(), |t| parse_volumes(&t))
}

/// Volume, 0 to 127; the louder side's if they differ
pub fn volume(pcm: &str) -> Option<i64> {
    volumes(pcm).into_iter().max()
}

pub fn set_volume(pcm: &str, volume: i64) -> io::Result<()> {
    let v = volume.clamp(0, volume_max());
    run("bluealsa-cli", &["volume", pcm, &v.to_string()])
        .map(|_| ())
        .ok_or_else(|| io::Error::other("the headphones' volume cannot be set"))
}

/// Whether all channels have the same volume, at most `max`
fn is_fine(volumes: &[i64], max: i64) -> bool {
    volumes.first().is_some_and(|&v| v <= max && volumes.iter().all(|&w| w == v))
}

/// Make the volume at most `volume_max` and the same on both sides (BlueALSA can leave one at 0
/// when the channels change); an error if that fails, and nothing should be played.
pub fn limit_volume(pcm: &str) -> io::Result<()> {
    let now = volumes(pcm);
    if is_fine(&now, volume_max()) {
        return Ok(());
    }
    set_volume(pcm, now.into_iter().max().unwrap_or(volume_max()))
}

/// Give a program that plays priority over others, else it has gaps on a busy processor.
pub fn prioritize(cmd: &mut Command) -> &mut Command {
    unsafe {
        cmd.pre_exec(|| {
            let mut p: libc::sched_param = std::mem::zeroed();
            p.sched_priority = 10;
            // not permitted without root: then it plays all the same
            libc::sched_setscheduler(0, libc::SCHED_FIFO, &p);
            Ok(())
        })
    }
}

/// What the sound card plays goes to the headphones, and not to its own outputs, while this lives.
pub struct FromCard(Child);

impl FromCard {
    /// None if this phone cannot do that, or not now: then play to [`device`]. Takes a second or two.
    pub fn start() -> Option<FromCard> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("exec {}", conf("card")?)]);
        unsafe {
            cmd.pre_exec(|| {
                // also when this app is killed
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        let mut this = FromCard(child.ok()?);
        let out = this.0.stdout.take()?;
        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || {
            // to its end, so that the command can go on writing
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tell.send(line);
            }
        });
        let ready = told.recv_timeout(Duration::from_secs(10)).is_ok_and(|l| l == "playing");
        (ready && this.runs()).then_some(this)
    }

    /// Not any more when the headphones are gone
    pub fn runs(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for FromCard {
    fn drop(&mut self) {
        if self.runs() {
            unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        }
        let _ = self.0.wait();
    }
}

/// Switch Bluetooth on and connect the headphones, or switch it off; in the background, and
/// also when the app ends meanwhile. `message` tells how it goes.
pub fn switch(on: bool) -> io::Result<Child> {
    let name = if on { "start" } else { "stop" };
    let out = fs::File::create(OUTPUT)?;
    background(name, &[], out.try_clone()?, out)
}

fn background(name: &str, args: &[&str], out: fs::File, err: fs::File) -> io::Result<Child> {
    let cmd = conf(name).ok_or_else(|| io::Error::other(format!("no \"{name}\" in {CONF}")))?;
    Command::new("sh")
        // the arguments as they are, whatever is in them
        .args(["-c", &format!("{cmd} \"$@\""), "sh"])
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stderr(err)
        .stdout(out)
        .spawn()
}

/// Whether other headphones can be paired from here.
pub fn can_pair() -> bool {
    conf("manage").is_some()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub address: String,
    pub name: String,
    pub connected: bool,
}

/// Lines of "ADDRESS connected|paired NAME", or with `found` of "ADDRESS NAME"
fn parse_devices(text: &str, found: bool) -> Vec<Device> {
    text.lines()
        .filter_map(|l| {
            let (address, rest) = l.split_once(' ')?;
            let (state, name) = if found { ("", rest) } else { rest.split_once(' ')? };
            let name = if name.trim().is_empty() { address } else { name.trim() };
            Some(Device { address: address.into(), name: name.into(), connected: state == "connected" })
        })
        .collect()
}

/// The paired headphones and speakers
pub fn devices() -> Vec<Device> {
    let Some(cmd) = conf("manage") else { return Vec::new() };
    parse_devices(&run("sh", &["-c", &format!("{cmd} devices")]).unwrap_or_default(), false)
}

/// Look for headphones and speakers in pairing mode, in the background: then ask `found`.
pub fn search() -> io::Result<Child> {
    background("manage", &["search"], fs::File::create(FOUND)?, fs::File::create(OUTPUT)?)
}

pub fn found() -> Vec<Device> {
    parse_devices(&fs::read_to_string(FOUND).unwrap_or_default(), true)
}

/// `args` for the `manage` command, in the background; `message` tells how it goes.
pub fn manage(args: &[&str]) -> io::Result<Child> {
    let out = fs::File::create(OUTPUT)?;
    background("manage", args, out.try_clone()?, out)
}

/// The last line the last command wrote
pub fn message() -> String {
    let text = fs::read_to_string(OUTPUT).unwrap_or_default();
    text.lines().last().unwrap_or_default().trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        let c = "# start = no\nstart = bt start\nstop =\nvolume_max=16\n";
        assert_eq!(setting(c, "start").as_deref(), Some("bt start"));
        assert_eq!(setting(c, "stop"), None);
        assert_eq!(setting(c, "volume_max").as_deref(), Some("16"));
    }

    #[test]
    fn device_lists() {
        let d = parse_devices("00:11 connected My Phones 2\n00:22 paired \nnonsense\n", false);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].address.as_str(), d[0].name.as_str(), d[0].connected), ("00:11", "My Phones 2", true));
        assert_eq!((d[1].name.as_str(), d[1].connected), ("00:22", false));
        let d = parse_devices("00:11 connected speaker\n", true);
        assert_eq!((d[0].name.as_str(), d[0].connected), ("connected speaker", false));
    }

    #[test]
    fn bluealsa_output() {
        let l = "/org/bluealsa/hci0/dev_00/a2dpsnk/source\n/org/bluealsa/hci0/dev_01/a2dpsrc/sink\n";
        assert_eq!(sink(l), Some("/org/bluealsa/hci0/dev_01/a2dpsrc/sink"));
        assert_eq!(sink(""), None);
        assert_eq!(parse_volumes("Volume: L: 11 R: 11\n"), [11, 11]);
        assert_eq!(parse_volumes("Volume: L: 11\n"), [11]);
        assert!(parse_volumes("").is_empty());
        assert!(is_fine(&[11, 11], 16));
        assert!(!is_fine(&[16, 0], 16));
        assert!(!is_fine(&[11, 90], 16));
        assert!(!is_fine(&[], 16));
    }
}

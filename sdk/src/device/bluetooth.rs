//! Music on Bluetooth headphones through BlueALSA (`bluealsa-cli`, the ALSA device "bluealsa").
//! That is no sound card, so its volume is set here and not in the mixer.
//!
//! How Bluetooth is switched on and off differs by phone: /etc/fbshell/bluetooth.conf (optional)
//! has `name = value` lines: `start` and `stop`, commands (`start` also connects the headphones
//! again), `volume_max`, the highest volume to offer, 1 to 127, and `device`, the ALSA device to
//! play to instead of "bluealsa", the headphones connected last.

use super::run;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

const CONF: &str = "/etc/fbshell/bluetooth.conf";
/// What the last start or stop command said
const OUTPUT: &str = "/run/fbshell-bluetooth.txt";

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

/// Switch Bluetooth on and connect the headphones, or switch it off; in the background, and
/// also when the app ends meanwhile. `message` tells how it goes.
pub fn switch(on: bool) -> io::Result<Child> {
    let name = if on { "start" } else { "stop" };
    let cmd = conf(name).ok_or_else(|| io::Error::other(format!("no \"{name}\" in {CONF}")))?;
    let out = fs::File::create(OUTPUT)?;
    Command::new("sh")
        .args(["-c", &cmd])
        .process_group(0)
        .stdin(Stdio::null())
        .stderr(out.try_clone()?)
        .stdout(out)
        .spawn()
}

/// The last line the start or stop command wrote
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

//! The status bar: clock, connectivity (Wi-Fi, Bluetooth, USB / LTE modem) and battery, read from the
//! usual Linux interfaces, with the Sony Ericsson P1i's own sources as fallbacks.

use crate::canvas::Canvas;
use embedded_graphics::mono_font::iso_8859_1::FONT_6X12;
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const BAR_H: usize = 14;

const BG: u32 = 0x1c2330;
const FG: u32 = 0xe8e8e8;
const DIM: u32 = 0x6c7380;
const GOOD: u32 = 0x58c46a;
const LOW: u32 = 0xe05050;
const BLUE: u32 = 0x5a96e0;

/// The Bluetooth rune, 5 pixels wide, the left one in bit 4
const RUNE: [u8; 9] = [0b00100, 0b00110, 0b10101, 0b01110, 0b00100, 0b01110, 0b10101, 0b00110, 0b00100];

#[derive(Clone, PartialEq, Default)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Clone, PartialEq, Default)]
pub struct Wifi {
    /// Network name while associated (None: up but not associated).
    pub ssid: Option<String>,
    /// Signal in dBm, if known.
    pub signal: Option<i32>,
}

#[derive(Clone, PartialEq, Default)]
pub enum Usb {
    #[default]
    None,
    /// USB network to a PC (gadget); true while the link is up.
    Pc(bool),
    /// A cellular modem on the USB host port (RNDIS, CDC Ethernet...); true while up.
    Modem(bool),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Bluetooth {
    /// Switched on, nothing connected
    On,
    Connected,
    /// Sound is being sent
    Active,
}

#[derive(Clone, PartialEq, Default)]
pub struct Status {
    pub clock: String,
    pub battery: Option<Battery>,
    pub wifi: Option<Wifi>,
    pub bluetooth: Option<Bluetooth>,
    pub usb: Usb,
    /// Messages not read yet, if there is a message service
    pub unread: Option<u32>,
    /// The modem has no room for new messages
    pub full: bool,
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

extern "C" {
    fn tzset();
}

/// The local time now.
pub fn local_time() -> libc::tm {
    unsafe {
        // localtime_r reads the zone once per process: tzset looks at /etc/localtime again,
        // so a new time zone (Settings) shows without a restart
        tzset();
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    }
}

fn clock() -> String {
    let tm = local_time();
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

fn battery() -> Option<Battery> {
    // power_supply class (most devices)
    if let Ok(dir) = fs::read_dir("/sys/class/power_supply") {
        for e in dir.flatten() {
            let p = e.path();
            if read(p.join("type")).as_deref() != Some("Battery") {
                continue;
            }
            if let Some(percent) = read(p.join("capacity")).and_then(|s| s.parse().ok()) {
                let status = read(p.join("status")).unwrap_or_default();
                return Some(Battery { percent, charging: status == "Charging" });
            }
        }
    }
    // P1i: p1ibat's status file (level from the modem; current > 0 while charging)
    let s = fs::read_to_string("/run/p1i-battery").ok()?;
    let get = |key: &str| {
        s.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
            .map(str::to_string)
    };
    let percent = get("level")
        .or_else(|| get("battery_percent"))
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|&v| v >= 0)?;
    let current = get("battery_current").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    Some(Battery { percent: percent.min(100) as u8, charging: current > 0 })
}

/// One request to wpa_supplicant's control socket for `iface`.
fn wpa(iface: &str, cmd: &str) -> Option<String> {
    let server = ["/run/wpa_supplicant", "/var/run/wpa_supplicant"]
        .iter()
        .map(|d| Path::new(d).join(iface))
        .find(|p| p.exists())?;
    let local = format!("/tmp/fbshell-wpa-{}", std::process::id());
    let _ = fs::remove_file(&local);
    let sock = UnixDatagram::bind(&local).ok()?;
    let reply = (|| {
        sock.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
        sock.connect(&server).ok()?;
        sock.send(cmd.as_bytes()).ok()?;
        let mut buf = [0u8; 4096];
        let n = sock.recv(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf[..n]).into_owned())
    })();
    let _ = fs::remove_file(&local);
    reply
}

fn field<'a>(reply: &'a str, key: &str) -> Option<&'a str> {
    reply.lines().find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
}

fn wifi() -> Option<Wifi> {
    let dir = fs::read_dir("/sys/class/net").ok()?;
    for e in dir.flatten() {
        let p = e.path();
        if !p.join("phy80211").exists() && !p.join("wireless").exists() {
            continue;
        }
        let flags = read(p.join("flags")).and_then(|f| u32::from_str_radix(f.trim_start_matches("0x"), 16).ok());
        if flags.unwrap_or(0) & 1 == 0 {
            continue; // interface down
        }
        let iface = e.file_name().to_string_lossy().into_owned();
        let mut w = Wifi::default();
        if read(p.join("operstate")).as_deref() == Some("up") {
            let status = wpa(&iface, "STATUS");
            let status = status.as_deref().unwrap_or("");
            w.ssid = Some(field(status, "ssid").unwrap_or("?").to_string());
            if let Some(bssid) = field(status, "bssid") {
                w.signal = wpa(&iface, "SIGNAL_POLL")
                    .and_then(|r| field(&r, "RSSI").and_then(|v| v.parse().ok()))
                    .or_else(|| {
                        wpa(&iface, &format!("BSS {bssid}"))
                            .and_then(|r| field(&r, "level").and_then(|v| v.parse().ok()))
                    });
            }
        }
        return Some(w);
    }
    None
}

/// The bytes the adapter `dev` has sent, from the kernel's counters (hci_sock.h, for which libc
/// has no names): the `byte_tx` that ends the struct hci_dev_info
fn sent(dev: u16) -> Option<u32> {
    const BTPROTO_HCI: libc::c_int = 1;
    const HCIGETDEVINFO: u32 = 0x8004_48d3;
    let mut info = [0u32; 23];
    unsafe {
        let s = libc::socket(libc::AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI);
        if s < 0 {
            return None;
        }
        info.as_mut_ptr().cast::<u16>().write(dev);
        let r = libc::ioctl(s, HCIGETDEVINFO as _, info.as_mut_ptr());
        libc::close(s);
        (r == 0).then_some(info[22])
    }
}

/// More than this many bytes a second are sound; commands and the like are a few hundred
const SOUND: f32 = 4000.0;

fn bluetooth() -> Option<Bluetooth> {
    static LAST: Mutex<Option<(Instant, u32)>> = Mutex::new(None);
    let names: Vec<String> =
        fs::read_dir("/sys/class/bluetooth").ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    // "hci0", and "hci0:1" for a connection
    let dev = names.iter().find_map(|n| n.strip_prefix("hci")?.parse().ok())?;
    let mut last = LAST.lock().unwrap();
    if !names.iter().any(|n| n.contains(':')) {
        *last = None;
        return Some(Bluetooth::On);
    }
    let now = sent(dev).map(|b| (Instant::now(), b));
    let sound = match (*last, now) {
        (Some((t0, b0)), Some((t, b))) => b.wrapping_sub(b0) as f32 > SOUND * (t - t0).as_secs_f32(),
        _ => false,
    };
    *last = now;
    Some(if sound { Bluetooth::Active } else { Bluetooth::Connected })
}

const MODEM_DRIVERS: &[&str] = &["rndis_host", "cdc_ether", "cdc_ncm", "cdc_mbim", "qmi_wwan"];

fn usb() -> Usb {
    let Ok(dir) = fs::read_dir("/sys/class/net") else { return Usb::None };
    let mut found = Usb::None;
    for e in dir.flatten() {
        let p = e.path();
        let up = read(p.join("operstate")).as_deref() == Some("up");
        let driver = fs::read_link(p.join("device/driver"))
            .ok()
            .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        if MODEM_DRIVERS.contains(&driver.as_str()) {
            return Usb::Modem(up);
        }
        if e.file_name().to_string_lossy().starts_with("usb") {
            found = Usb::Pc(up);
        }
    }
    found
}

/// The unread messages, from the services of fbshell-messages and fbshell-telegram, and whether
/// the modem is full
fn messages() -> (Option<u32>, bool) {
    let sms = fs::read_to_string("/run/fbshell-messages").unwrap_or_default();
    let telegram = fs::read_to_string("/run/fbshell-telegram").unwrap_or_default();
    count(&sms, &telegram)
}

fn count(sms: &str, telegram: &str) -> (Option<u32>, bool) {
    let get = |text, key| field(text, key).and_then(|v| v.parse::<u32>().ok());
    let full = matches!((get(sms, "used"), get(sms, "total")), (Some(used), Some(total)) if total > 0 && used >= total);
    let unread = [get(sms, "unread"), get(telegram, "unread")];
    (unread.iter().flatten().copied().reduce(u32::saturating_add), full)
}

impl Status {
    pub fn read() -> Status {
        let (unread, full) = messages();
        Status { clock: clock(), battery: battery(), wifi: wifi(), bluetooth: bluetooth(), usb: usb(), unread, full }
    }

    pub fn draw(&self, c: &mut Canvas) {
        let w = c.w as i32;
        let font = &FONT_6X12;
        c.fill(0, 0, w, BAR_H as i32, BG);
        let mut left = c.text(3, 1, &self.clock, font, FG, None) + 8;
        let unread = self.unread.unwrap_or(0);
        if unread > 0 || self.full {
            // an envelope; red: the modem is full, so no new ones can come
            let color = if self.full { LOW } else { FG };
            c.frame(left, 3, 13, 9, color);
            for i in 0..6 {
                c.fill(left + 1 + i, 4 + i * 2 / 3, 1, 1, color);
                c.fill(left + 11 - i, 4 + i * 2 / 3, 1, 1, color);
            }
            left += 15;
            if unread > 0 {
                left = c.text(left, 1, &unread.to_string(), font, color, None);
            }
            left += 8;
        }

        // from the right edge: battery, USB / modem, Bluetooth, Wi-Fi
        let mut x = w - 3;
        if let Some(b) = &self.battery {
            x -= 17;
            let color = if b.charging {
                GOOD
            } else if b.percent <= 15 {
                LOW
            } else {
                FG
            };
            c.frame(x, 3, 15, 8, FG);
            c.fill(x + 15, 5, 2, 4, FG);
            c.fill(x + 2, 5, (11 * b.percent as i32 + 50) / 100, 4, color);
            let label = format!("{}{}%", if b.charging { "+" } else { "" }, b.percent);
            x -= 2 + 6 * label.len() as i32;
            c.text(x, 1, &label, font, color, None);
            x -= 8;
        }
        let usb = match self.usb {
            Usb::Pc(up) => Some(("USB", up)),
            Usb::Modem(up) => Some(("LTE", up)),
            Usb::None => None,
        };
        if let Some((label, up)) = usb {
            x -= 18;
            c.text(x, 1, label, font, if up { FG } else { DIM }, None);
            x -= 8;
        }
        if let Some(bt) = self.bluetooth {
            // grey: on; blue: connected; with a dot on each side: playing
            let color = if bt == Bluetooth::On { DIM } else { BLUE };
            x -= 11;
            for (row, bits) in RUNE.iter().enumerate() {
                for col in (0..5).filter(|col| bits & (16 >> col) != 0) {
                    c.fill(x + 3 + col, 2 + row as i32, 1, 1, color);
                }
            }
            if bt == Bluetooth::Active {
                c.fill(x, 6, 2, 2, color);
                c.fill(x + 9, 6, 2, 2, color);
            }
            x -= 6;
        }
        if let Some(wifi) = &self.wifi {
            // four bars, 2 px wide, 3 to 9 px high
            let bars = match (wifi.ssid.is_some(), wifi.signal) {
                (false, _) => 0,
                (true, None) => 4,
                (true, Some(s)) if s >= -60 => 4,
                (true, Some(s)) if s >= -70 => 3,
                (true, Some(s)) if s >= -80 => 2,
                (true, Some(_)) => 1,
            };
            x -= 12;
            for i in 0..4 {
                let h = 3 + 2 * i;
                c.fill(x + 3 * i, 11 - h, 2, h, if i < bars { FG } else { DIM });
            }
            if let Some(ssid) = &wifi.ssid {
                let room = ((x - 4 - left) / 6).max(0) as usize;
                let name: String = if ssid.chars().count() > room {
                    ssid.chars().take(room.saturating_sub(1)).chain(std::iter::once('~')).collect()
                } else {
                    ssid.clone()
                };
                let end = x - 4;
                c.text(end - 6 * name.chars().count() as i32, 1, &name, font, FG, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn envelope() {
        assert_eq!(count("", ""), (None, false));
        assert_eq!(count("unread=2\nused=3\ntotal=50\n", ""), (Some(2), false));
        assert_eq!(count("unread=2\nused=50\ntotal=50\n", "state=ready\nunread=3\n"), (Some(5), true));
        assert_eq!(count("", "unread=1\n"), (Some(1), false));
    }
}

//! Wi-Fi through wpa_supplicant's control socket: state, scan, connect; the interface up or
//! down, power save, an address by DHCP.

use super::run;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const CTRL_DIRS: [&str; 2] = ["/run/wpa_supplicant", "/var/run/wpa_supplicant"];
/// Configuration wpa_supplicant is started with when it is not running yet.
const CONF: &str = "/etc/wpa_supplicant/fbshell.conf";

/// The first wireless interface (one with phy80211).
pub fn interface() -> Option<String> {
    let mut v: Vec<String> = fs::read_dir("/sys/class/net")
        .ok()?
        .flatten()
        .filter(|e| e.path().join("phy80211").exists() || e.path().join("wireless").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v.into_iter().next()
}

pub fn is_up(iface: &str) -> bool {
    fs::read_to_string(format!("/sys/class/net/{iface}/flags"))
        .ok()
        .and_then(|f| u32::from_str_radix(f.trim().trim_start_matches("0x"), 16).ok())
        .map_or(false, |f| f & 1 != 0)
}

/// The interface's IPv4 address, if it has one.
pub fn address(iface: &str) -> Option<String> {
    let out = run("ip", &["-4", "-o", "addr", "show", "dev", iface])?;
    out.split_whitespace().skip_while(|w| *w != "inet").nth(1).map(|a| a.to_string())
}

fn socket(iface: &str) -> Option<PathBuf> {
    CTRL_DIRS.iter().map(|d| Path::new(d).join(iface)).find(|p| p.exists())
}

/// One request to wpa_supplicant; its reply.
pub fn request(iface: &str, cmd: &str) -> io::Result<String> {
    let server = socket(iface).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "wpa_supplicant is not running"))?;
    let local = format!("/tmp/fbshell-sdk-{}-{}", std::process::id(), iface);
    let _ = fs::remove_file(&local);
    let sock = UnixDatagram::bind(&local)?;
    let result = (|| {
        sock.set_read_timeout(Some(Duration::from_secs(3)))?;
        sock.connect(&server)?;
        sock.send(cmd.as_bytes())?;
        let mut buf = vec![0u8; 16384];
        let n = sock.recv(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    })();
    let _ = fs::remove_file(&local);
    result
}

fn ok(reply: io::Result<String>) -> io::Result<()> {
    let r = reply?;
    if r.starts_with("FAIL") {
        return Err(io::Error::new(io::ErrorKind::Other, r.trim().to_string()));
    }
    Ok(())
}

/// Bring the interface up (starting wpa_supplicant if needed) or down, with DHCP.
pub fn set_up(iface: &str, up: bool) -> io::Result<()> {
    if !up {
        dhcp_release(iface);
    }
    let state = if up { "up" } else { "down" };
    run("ip", &["link", "set", iface, state]).ok_or_else(|| io::Error::new(io::ErrorKind::Other, "ip link failed"))?;
    if up && socket(iface).is_none() {
        if !Path::new(CONF).exists() {
            let _ = fs::create_dir_all("/etc/wpa_supplicant");
            fs::write(CONF, "ctrl_interface=/run/wpa_supplicant\nupdate_config=1\n")?;
        }
        Command::new("wpa_supplicant")
            .args(["-B", "-i", iface, "-c", CONF])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        for _ in 0..20 {
            if socket(iface).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if up {
        dhcp(iface)?;
    }
    Ok(())
}

/// `key=value` lines of STATUS (wpa_state, ssid, bssid, ip_address, ...).
pub fn status(iface: &str) -> HashMap<String, String> {
    request(iface, "STATUS")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

pub fn scan(iface: &str) -> io::Result<()> {
    ok(request(iface, "SCAN"))
}

#[derive(Clone, Debug)]
pub struct Network {
    pub bssid: String,
    pub ssid: String,
    /// dBm
    pub signal: i32,
    pub secured: bool,
}

/// The last scan's results, strongest first, one entry per network name.
pub fn scan_results(iface: &str) -> Vec<Network> {
    let mut v: Vec<Network> = request(iface, "SCAN_RESULTS")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 5 && !f[4].is_empty()).then(|| Network {
                bssid: f[0].to_string(),
                ssid: f[4].to_string(),
                signal: f[2].parse().unwrap_or(-100),
                secured: f[3].contains("WPA") || f[3].contains("RSN") || f[3].contains("WEP"),
            })
        })
        .collect();
    v.sort_by(|a, b| b.signal.cmp(&a.signal));
    let mut seen = std::collections::HashSet::new();
    v.retain(|n| seen.insert(n.ssid.clone()));
    v
}

/// Connect to `ssid` (WPA2-PSK with `passphrase`, open without) and remember it.
pub fn connect(iface: &str, ssid: &str, passphrase: Option<&str>) -> io::Result<()> {
    // reuse a saved entry of the same name
    let saved = request(iface, "LIST_NETWORKS").unwrap_or_default();
    let id = saved
        .lines()
        .skip(1)
        .find(|l| l.split('\t').nth(1) == Some(ssid))
        .and_then(|l| l.split('\t').next().map(str::to_string));
    let id = match id {
        Some(id) => id,
        None => request(iface, "ADD_NETWORK")?.trim().to_string(),
    };
    let quoted = |s: &str| format!("\"{}\"", s.replace('"', "\\\""));
    ok(request(iface, &format!("SET_NETWORK {id} ssid {}", quoted(ssid))))?;
    match passphrase {
        Some(p) => ok(request(iface, &format!("SET_NETWORK {id} psk {}", quoted(p))))?,
        None => ok(request(iface, &format!("SET_NETWORK {id} key_mgmt NONE")))?,
    }
    ok(request(iface, &format!("SELECT_NETWORK {id}")))?;
    let _ = request(iface, "SAVE_CONFIG");
    dhcp(iface)
}

pub fn disconnect(iface: &str) -> io::Result<()> {
    ok(request(iface, "DISCONNECT"))
}

/// udhcpc's script: address, routes and DNS. The Wi-Fi's two half routes go before another
/// interface's default route (USB) without removing it, and vanish with the address; the
/// name servers from before are put back by "deconfig".
const DHCP_SCRIPT: &str = r#"#!/bin/sh
# written by fbshell, run by udhcpc
SAVED=/etc/fbshell/resolv.conf.saved
case "$1" in
bound|renew)
	[ "$1" = renew ] || ip addr flush dev "$interface"
	ip addr replace "$ip/${mask:-24}" dev "$interface"
	if [ -n "$router" ]; then
		ip route replace 0.0.0.0/1 via "${router%% *}" dev "$interface"
		ip route replace 128.0.0.0/1 via "${router%% *}" dev "$interface"
	fi
	if [ -n "$dns" ]; then
		[ -e "$SAVED" ] || cat /etc/resolv.conf > "$SAVED"
		for d in $dns; do echo "nameserver $d"; done > /etc/resolv.conf
	fi ;;
deconfig)
	ip addr flush dev "$interface"
	[ ! -e "$SAVED" ] || { cat "$SAVED" > /etc/resolv.conf && rm "$SAVED"; } ;;
esac
"#;
/// Not in /run: Debian mounts it noexec, and udhcpc runs the script directly.
const DHCP_SCRIPT_PATH: &str = "/etc/fbshell/udhcpc.sh";

fn dhcp_stop(iface: &str) {
    let _ = Command::new("pkill").args(["-f", &format!("udhcpc -i {iface} ")]).status();
}

/// Get an address by DHCP and keep it, in the background (BusyBox udhcpc): asks until there is
/// an answer, so it can be started before the network is joined. Started over by each call.
pub fn dhcp(iface: &str) -> io::Result<()> {
    if let Some(dir) = Path::new(DHCP_SCRIPT_PATH).parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(DHCP_SCRIPT_PATH, DHCP_SCRIPT)?;
    fs::set_permissions(DHCP_SCRIPT_PATH, fs::Permissions::from_mode(0o755))?;
    dhcp_stop(iface);
    let prog = if ["/sbin/udhcpc", "/usr/sbin/udhcpc", "/usr/bin/udhcpc"].iter().any(|p| Path::new(p).exists()) {
        "udhcpc"
    } else {
        "busybox udhcpc"
    };
    // its own process group and parent: it outlives the app and its terminal
    let cmd = format!("{prog} -i {iface} -f -s {DHCP_SCRIPT_PATH} -t 3 -T 2 -A 8 &");
    Command::new("sh")
        .args(["-c", &cmd])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    Ok(())
}

/// End DHCP; the address, the routes and the name servers go.
pub fn dhcp_release(iface: &str) {
    dhcp_stop(iface);
    if Path::new(DHCP_SCRIPT_PATH).exists() {
        let _ = Command::new("sh").args([DHCP_SCRIPT_PATH, "deconfig"]).env("interface", iface).status();
    }
}

pub fn power_save(iface: &str) -> Option<bool> {
    run("iw", &["dev", iface, "get", "power_save"]).map(|s| s.contains(": on"))
}

pub fn set_power_save(iface: &str, on: bool) -> io::Result<()> {
    run("iw", &["dev", iface, "set", "power_save", if on { "on" } else { "off" }])
        .map(|_| ())
        .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "iw failed"))
}

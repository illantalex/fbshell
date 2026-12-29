//! Settings: display and keypad light, sound volume, output and equalizer, Wi-Fi (on/off, networks,
//! password, power save), Bluetooth headphones, time zone, and about the phone. Back goes up a page.

use fbshell_sdk::device::mixer::{self, Kind};
use fbshell_sdk::device::{bluetooth, timezone, wifi, Backlight, Led};
use fbshell_sdk::ui::{fit, App, Flow, Frame, Rect};
use std::fs;
use std::time::Duration;

const ROUTE: &str = "Playback Route";
const EQUALIZER: &str = "Equalizer";

enum Page {
    Menu,
    Display,
    Sound,
    Equalizer,
    Wifi,
    Networks,
    Password(String),
    Bluetooth,
    Zone(String),
    About,
}

struct State {
    page: Page,
    sel: usize,
    top: usize,
    iface: Option<String>,
    wifi: std::collections::HashMap<String, String>,
    networks: Vec<wifi::Network>,
    password: String,
    show_password: bool,
    message: String,
    /// ask for an address once associated
    want_dhcp: bool,
    /// Bluetooth is being switched on (true) or off
    switching: Option<(bool, std::process::Child)>,
    headphones: Option<String>,
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn meminfo(key: &str) -> u64 {
    read("/proc/meminfo")
        .lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

fn battery() -> String {
    let p1i = read("/run/p1i-battery");
    if let Some(l) = p1i.lines().find_map(|l| l.strip_prefix("level=")) {
        return format!("{l}%");
    }
    if let Ok(d) = fs::read_dir("/sys/class/power_supply") {
        for e in d.flatten() {
            let c = read(&format!("{}/capacity", e.path().display()));
            if !c.trim().is_empty() {
                return format!("{}%", c.trim());
            }
        }
    }
    "unknown".into()
}

impl State {
    fn go(&mut self, page: Page) {
        self.page = page;
        self.sel = 0;
        self.top = 0;
        self.message.clear();
    }

    fn refresh_wifi(&mut self) {
        self.iface = wifi::interface();
        self.wifi = match &self.iface {
            Some(i) if wifi::is_up(i) => wifi::status(i),
            _ => Default::default(),
        };
        if let Some(i) = &self.iface {
            if self.want_dhcp && self.wifi.get("wpa_state").map(String::as_str) == Some("COMPLETED") {
                self.want_dhcp = false;
                // already asking, but its next try may be seconds away
                if wifi::address(i).is_none() {
                    let _ = wifi::dhcp(i);
                }
            }
        }
    }
}

/// Where Bluetooth stands, after looking whether a start or stop has ended
fn bluetooth_state(s: &mut State) -> String {
    if let Some((on, child)) = &mut s.switching {
        if matches!(child.try_wait(), Ok(None)) {
            return if *on { "Connecting" } else { "Switching off" }.into();
        }
        s.switching = None;
        s.headphones = bluetooth::headphones();
    }
    if s.headphones.is_some() {
        "Headphones connected"
    } else if bluetooth::is_on() {
        "On, no headphones"
    } else {
        "Off"
    }
    .into()
}

fn menu(f: &mut Frame, s: &mut State) {
    f.header("Settings");
    let backlight = Backlight::backlight().map(|b| format!("Brightness {}/{}", b.get(), b.max)).unwrap_or_default();
    let sound = mixer::volume(0).map(|c| match c.kind {
        Kind::Integer { min, max } if max > min => format!("Volume {}%", (c.value - min) * 100 / (max - min)),
        _ => String::new(),
    });
    let wifi = match (&s.iface, s.wifi.get("wpa_state")) {
        (None, _) => "No Wi-Fi".to_string(),
        (Some(i), _) if !wifi::is_up(i) => "Off".to_string(),
        (_, Some(st)) if st == "COMPLETED" => format!("Connected: {}", s.wifi.get("ssid").cloned().unwrap_or_default()),
        (_, st) => format!("On, {}", st.map(|s| s.to_lowercase()).unwrap_or_else(|| "starting".into())),
    };
    let mut items = vec![
        ("Display".to_string(), backlight),
        ("Sound".to_string(), sound.unwrap_or_default()),
        ("Wi-Fi".to_string(), wifi),
        ("Time zone".to_string(), timezone::current().unwrap_or_else(|| "unknown".into())),
        ("About".to_string(), "Phone, system, battery".to_string()),
    ];
    let mut pages = vec![Page::Display, Page::Sound, Page::Wifi, Page::Zone(String::new()), Page::About];
    if bluetooth::available() {
        items.insert(3, ("Bluetooth".to_string(), bluetooth_state(s)));
        pages.insert(3, Page::Bluetooth);
    }
    if let Some(i) = f.list(Rect::new(0, 2, 40, 20), &items, &mut s.sel, &mut s.top) {
        s.go(pages.swap_remove(i));
    }
}

fn display(f: &mut Frame) {
    f.header("Display");
    let t = f.theme();
    let mut y = 3;
    for (name, dev) in [("Backlight", Backlight::backlight()), ("Keypad light", Led::led(&["kbd"]))] {
        let Some(d) = dev else { continue };
        let mut v = d.get() as i64;
        f.label(2, y, &format!("{name}: {}/{}", v, d.max), t.fg);
        if f.slider(Rect::new(2, y + 2, 36, 2), &mut v, if name == "Backlight" { 1 } else { 0 }, d.max as i64) {
            let _ = d.set(v as u32);
        }
        y += 6;
    }
}

fn sound(f: &mut Frame, s: &mut State) {
    f.header("Sound");
    let t = f.theme();
    match mixer::volume(0) {
        Some(c) => {
            if let Kind::Integer { min, max } = c.kind {
                let mut v = c.value;
                f.label(2, 3, &format!("{}: {v}", c.name), t.fg);
                if f.slider(Rect::new(2, 5, 36, 2), &mut v, min, max) {
                    let _ = mixer::set(0, &c.name, &v.to_string());
                }
            }
        }
        None => f.label(2, 3, "No volume control", t.dim),
    }
    if let Some(r) = mixer::find(0, ROUTE) {
        if let Kind::Enumerated { items } = r.kind {
            f.label(2, 9, "Output", t.fg);
            let outputs = mixer::outputs(&items);
            let cols = Rect::new(2, 11, 36, 3).columns(outputs.len().max(1) as u16, 2);
            for ((i, name), rect) in outputs.into_iter().zip(cols) {
                if f.toggle(rect, name, r.value == i as i64) {
                    let _ = mixer::set(0, ROUTE, name);
                }
            }
        }
    }
    if let Some((items, now)) = equalizers() {
        let name = items.get(now).map(String::as_str).unwrap_or("-");
        if f.button(Rect::new(2, 16, 36, 3), &format!("Equalizer: {name}")) {
            s.go(Page::Equalizer);
            s.sel = now;
        }
    }
}

/// The sound card's equalizer settings and the current one
fn equalizers() -> Option<(Vec<String>, usize)> {
    let c = mixer::find(0, EQUALIZER)?;
    match c.kind {
        Kind::Enumerated { items } => Some((items, c.value as usize)),
        _ => None,
    }
}

/// Stays open after a choice, to compare them by ear
fn equalizer(f: &mut Frame, s: &mut State) {
    f.header("Equalizer");
    let Some((names, now)) = equalizers() else { return };
    let items: Vec<(String, String)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), if i == now { "selected".into() } else { String::new() }))
        .collect();
    if let Some(i) = f.list(Rect::new(0, 1, 40, 22), &items, &mut s.sel, &mut s.top) {
        let _ = mixer::set(0, EQUALIZER, &names[i]);
    }
}

fn wifi_page(f: &mut Frame, s: &mut State) {
    f.header("Wi-Fi");
    let t = f.theme();
    let Some(iface) = s.iface.clone() else {
        f.label(2, 3, "No wireless interface", t.dim);
        return;
    };
    let up = wifi::is_up(&iface);
    if f.toggle(Rect::new(2, 2, 36, 3), if up { "Wi-Fi on" } else { "Wi-Fi off" }, up) {
        match wifi::set_up(&iface, !up) {
            Ok(()) => {
                s.want_dhcp = !up;
                s.message.clear();
            }
            Err(e) => s.message = e.to_string(),
        }
        s.refresh_wifi();
    }
    if up {
        let state = s.wifi.get("wpa_state").cloned().unwrap_or_else(|| "starting".into());
        f.label(2, 6, &format!("State:   {}", state.to_lowercase()), t.fg);
        f.label(2, 7, &format!("Network: {}", s.wifi.get("ssid").cloned().unwrap_or_else(|| "-".into())), t.fg);
        let addr = wifi::address(&iface).unwrap_or_else(|| "-".into());
        f.label(2, 8, &format!("Address: {addr}"), t.fg);

        let row = Rect::new(2, 10, 36, 3).columns(2, 2);
        if f.button(row[0], "Networks") {
            let _ = wifi::scan(&iface);
            s.networks = wifi::scan_results(&iface);
            s.go(Page::Networks);
            return;
        }
        if f.button(row[1], "Disconnect") {
            let _ = wifi::disconnect(&iface);
        }
        let ps = wifi::power_save(&iface).unwrap_or(false);
        if f.toggle(Rect::new(2, 14, 36, 3), if ps { "Power save on" } else { "Power save off" }, ps) {
            let _ = wifi::set_power_save(&iface, !ps);
        }
    }
    if !s.message.is_empty() {
        f.label(2, 20, &fit(&s.message, 36), t.bad);
    }
}

fn bluetooth_page(f: &mut Frame, s: &mut State) {
    f.header("Bluetooth");
    let t = f.theme();
    let state = bluetooth_state(s);
    let busy = s.switching.is_some();
    let on = bluetooth::is_on();
    let mut switch = None;
    if f.toggle(Rect::new(2, 2, 36, 3), if on { "Bluetooth on" } else { "Bluetooth off" }, on) {
        switch = Some(!on);
    }
    f.label(2, 6, &format!("State: {state}"), t.fg);
    if on && s.headphones.is_none() && f.button(Rect::new(2, 8, 36, 3), "Connect the headphones") {
        switch = Some(true);
    }
    if let (Some(on), false) = (switch, busy) {
        match bluetooth::switch(on) {
            Ok(child) => {
                s.switching = Some((on, child));
                s.message.clear();
            }
            Err(e) => s.message = e.to_string(),
        }
    }
    if let Some(pcm) = &s.headphones {
        if let Some(mut v) = bluetooth::volume(pcm) {
            f.label(2, 8, &format!("Volume: {v}"), t.fg);
            if f.slider(Rect::new(2, 10, 36, 2), &mut v, 1, bluetooth::volume_max()) {
                let _ = bluetooth::set_volume(pcm, v);
            }
        }
    }
    f.label(2, 14, &fit(&bluetooth::message(), 36), t.dim);
    if !s.message.is_empty() {
        f.label(2, 20, &fit(&s.message, 36), t.bad);
    }
}

fn networks(f: &mut Frame, s: &mut State) {
    f.header("Wi-Fi networks");
    let t = f.theme();
    let Some(iface) = s.iface.clone() else { return };
    if s.networks.is_empty() {
        f.label(2, 3, "Scanning...", t.dim);
    }
    let items: Vec<(String, String)> = s
        .networks
        .iter()
        .map(|n| (n.ssid.clone(), format!("{} dBm, {}", n.signal, if n.secured { "secured" } else { "open" })))
        .collect();
    if let Some(i) = f.list(Rect::new(0, 1, 40, 18), &items, &mut s.sel, &mut s.top) {
        let n = s.networks[i].clone();
        if n.secured {
            s.password.clear();
            s.go(Page::Password(n.ssid));
            return;
        }
        match wifi::connect(&iface, &n.ssid, None) {
            Ok(()) => {
                s.want_dhcp = true;
                s.go(Page::Wifi);
            }
            Err(e) => s.message = e.to_string(),
        }
    }
    if f.button(Rect::new(2, 20, 36, 3), "Scan again") {
        let _ = wifi::scan(&iface);
        s.networks.clear();
    }
}

fn password(f: &mut Frame, s: &mut State, ssid: &str) {
    f.header("Wi-Fi password");
    let t = f.theme();
    let Some(iface) = s.iface.clone() else { return };
    f.label(2, 3, &fit(&format!("Network: {ssid}"), 36), t.fg);
    f.label(2, 5, "Password", t.dim);
    let entered = f.input(Rect::new(2, 6, 36, 3), &mut s.password, !s.show_password);
    if f.toggle(Rect::new(2, 10, 17, 3), "Show", s.show_password) {
        s.show_password = !s.show_password;
    }
    if f.button(Rect::new(21, 10, 17, 3), "Connect") || entered {
        if s.password.len() < 8 {
            s.message = "at least 8 characters".into();
        } else {
            match wifi::connect(&iface, ssid, Some(&s.password)) {
                Ok(()) => {
                    s.password.clear();
                    s.want_dhcp = true;
                    s.go(Page::Wifi);
                    return;
                }
                Err(e) => s.message = e.to_string(),
            }
        }
    }
    if !s.message.is_empty() {
        f.label(2, 14, &fit(&s.message, 36), t.bad);
    }
}

fn zone(f: &mut Frame, s: &mut State, dir: &str) {
    f.header(if dir.is_empty() { "Time zone" } else { dir });
    let t = f.theme();
    f.label(1, 1, &fit(&format!("Now: {}", timezone::current().unwrap_or_default()), 38), t.dim);
    let entries = timezone::list(dir);
    let items: Vec<(String, String)> = entries
        .iter()
        .map(|(n, is_dir)| (n.replace('_', " "), if *is_dir { "region".into() } else { String::new() }))
        .collect();
    if let Some(i) = f.list(Rect::new(0, 2, 40, 21), &items, &mut s.sel, &mut s.top) {
        let (name, is_dir) = &entries[i];
        let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
        if *is_dir {
            s.go(Page::Zone(path));
        } else if timezone::set(&path).is_ok() {
            s.go(Page::Menu);
        }
    }
}

fn about(f: &mut Frame) {
    f.header("About");
    let t = f.theme();
    let model = read("/proc/device-tree/model").trim_end_matches('\0').to_string();
    let kernel = read("/proc/sys/kernel/osrelease").trim().to_string();
    let build = read("/proc/sys/kernel/version").trim().to_string();
    let up = read("/proc/uptime").split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let lines = [
        ("Phone", model),
        ("Linux", kernel),
        ("Build", build),
        ("Uptime", format!("{}h {:02}m", up / 3600, up / 60 % 60)),
        ("Memory", format!("{} of {} MB free", meminfo("MemAvailable:") / 1024, meminfo("MemTotal:") / 1024)),
        ("Battery", battery()),
    ];
    for (i, (k, v)) in lines.iter().enumerate() {
        let y = 2 + 3 * i as u16;
        f.label(2, y, k, t.dim);
        f.label(4, y + 1, &fit(v, 35), t.fg);
    }
}

fn main() -> std::io::Result<()> {
    let mut s = State {
        page: Page::Menu,
        sel: 0,
        top: 0,
        iface: None,
        wifi: Default::default(),
        networks: Vec::new(),
        password: String::new(),
        show_password: false,
        message: String::new(),
        want_dhcp: false,
        switching: None,
        headphones: bluetooth::headphones(),
    };
    s.refresh_wifi();
    App::new()?.tick(Duration::from_secs(2)).run(|f: &mut Frame| {
        if f.event == fbshell_sdk::ui::Event::Tick {
            s.refresh_wifi();
            if matches!(s.page, Page::Menu | Page::Bluetooth) {
                s.headphones = bluetooth::headphones();
            }
            if let (Page::Networks, Some(i)) = (&s.page, &s.iface) {
                s.networks = wifi::scan_results(i);
            }
        }
        // Back: up one page (the menu itself closes the app)
        if !matches!(s.page, Page::Menu) && f.back() {
            let up = match &s.page {
                Page::Equalizer => Page::Sound,
                Page::Networks | Page::Password(_) => Page::Wifi,
                Page::Zone(d) if d.contains('/') => Page::Zone(d.rsplit_once('/').unwrap().0.to_string()),
                Page::Zone(d) if !d.is_empty() => Page::Zone(String::new()),
                _ => Page::Menu,
            };
            s.go(up);
        }
        match &s.page {
            Page::Menu => menu(f, &mut s),
            Page::Display => display(f),
            Page::Sound => sound(f, &mut s),
            Page::Equalizer => equalizer(f, &mut s),
            Page::Wifi => wifi_page(f, &mut s),
            Page::Bluetooth => bluetooth_page(f, &mut s),
            Page::Networks => networks(f, &mut s),
            Page::Password(ssid) => {
                let ssid = ssid.clone();
                password(f, &mut s, &ssid)
            }
            Page::Zone(d) => {
                let d = d.clone();
                zone(f, &mut s, &d)
            }
            Page::About => about(f),
        }
        Flow::Continue
    })
}

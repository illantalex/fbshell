//! ALSA mixer controls, through `amixer` (alsa-utils): read all controls of a card, set one.

use super::run;
use std::io;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Integer { min: i64, max: i64 },
    Enumerated { items: Vec<String> },
    Boolean,
}

#[derive(Clone, Debug)]
pub struct Control {
    pub name: String,
    pub kind: Kind,
    /// the (first) value: a number, an item index, 0/1
    pub value: i64,
}

/// All controls of `card` (from `amixer -c CARD contents`).
pub fn controls(card: u32) -> Vec<Control> {
    let Some(text) = run("amixer", &["-c", &card.to_string(), "contents"]) else { return Vec::new() };
    let mut out: Vec<Control> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("numid=") {
            let name = rest.split("name='").nth(1).and_then(|s| s.rsplit_once('\'')).map(|(n, _)| n.to_string());
            if let Some(name) = name {
                out.push(Control { name, kind: Kind::Boolean, value: 0 });
            }
        } else if let Some(c) = out.last_mut() {
            if let Some(info) = t.strip_prefix("; type=") {
                let field = |key: &str| {
                    info.split(',').find_map(|f| f.strip_prefix(key)).and_then(|v| v.parse::<i64>().ok())
                };
                c.kind = if info.starts_with("INTEGER") {
                    Kind::Integer { min: field("min=").unwrap_or(0), max: field("max=").unwrap_or(100) }
                } else if info.starts_with("ENUMERATED") {
                    Kind::Enumerated { items: Vec::new() }
                } else {
                    Kind::Boolean
                };
            } else if let Some(item) = t.strip_prefix("; Item #") {
                if let (Kind::Enumerated { items }, Some((_, name))) = (&mut c.kind, item.split_once(' ')) {
                    items.push(name.trim_matches('\'').to_string());
                }
            } else if let Some(v) = t.strip_prefix(": values=") {
                let first = v.split(',').next().unwrap_or("");
                c.value = match first {
                    "on" => 1,
                    "off" => 0,
                    n => n.parse().unwrap_or(0),
                };
            }
        }
    }
    out
}

/// Set control `name` of `card` to `value` (a number, item name or index, on/off).
pub fn set(card: u32, name: &str, value: &str) -> io::Result<()> {
    run("amixer", &["-c", &card.to_string(), "-q", "cset", &format!("name={name}"), value])
        .map(|_| ())
        .ok_or_else(|| io::Error::new(io::ErrorKind::Other, format!("amixer cset {name} failed")))
}

/// The main playback volume: an integer control named "... Volume", "Playback" or
/// "Master" preferred.
pub fn volume(card: u32) -> Option<Control> {
    let all = controls(card);
    let ints = || all.iter().filter(|c| matches!(c.kind, Kind::Integer { .. }) && c.name.contains("Volume"));
    ints()
        .find(|c| c.name.contains("Playback") || c.name.contains("Master"))
        .or_else(|| ints().next())
        .cloned()
}

/// A control by name, if the card has it.
pub fn find(card: u32, name: &str) -> Option<Control> {
    controls(card).into_iter().find(|c| c.name == name)
}

/// The outputs to offer for music and radio among a route control's items, with their
/// indices. Without the routes for calls: they play 8 kHz mono only, and on the P1i stand still
/// (and the player with it) unless the modem is set up first, as for a call.
pub fn outputs(items: &[String]) -> Vec<(usize, &str)> {
    items
        .iter()
        .map(String::as_str)
        .enumerate()
        .filter(|(_, name)| !matches!(*name, "Earpiece" | "Speakerphone" | "Headset" | "Bluetooth"))
        .collect()
}

//! FM radio: the V4L2 tuner (/dev/radio0) with seek, fine tuning, signal and volume. The
//! last station is remembered in ~/.config/fbshell/radio. The headset cable is the antenna.
//! Records what is playing, 48 kHz stereo, to where the sound recorder has its recordings.
//!
//! Where the card has an "Audio Source" control (the P1i's audio DSP, after a handover with
//! Symbian's FM radio playing), it is switched to FM while the app runs; without one the
//! tuner's audio needs its own path to the speaker or headphones.

use fbshell_sdk::device::mixer::{self, Control, Kind};
use fbshell_sdk::device::radio::Radio;
use fbshell_sdk::device::opus;
use fbshell_sdk::device::sound::{self, Format, Recorder, Recording};
use fbshell_sdk::device::volume::News;
use fbshell_sdk::ui::{fit, App, Flow, Frame, Rect};
use std::fs;
use std::time::Duration;

const DEVICE: &str = "/dev/radio0";
const SOURCE: &str = "Audio Source";
const ROUTE: &str = "Playback Route";

fn config() -> String {
    format!("{}/.config/fbshell/radio", std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

fn time(s: f32) -> String {
    let s = s as u32;
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

fn record(freq: f64) -> std::io::Result<Recorder> {
    let format = if opus::available() { Format::Opus } else { Format::Wav };
    let name = format!("FM {freq:.1} {}.{}", sound::stamp(), format.extension());
    let how = Recording { card: 0, rate: 48000, channels: 2, format, before: None, after: None };
    Recorder::start(&sound::recordings_folder().join(name), how)
}

fn main() -> std::io::Result<()> {
    let radio = Radio::open(DEVICE);
    let saved: Option<f64> = fs::read_to_string(config()).ok().and_then(|s| s.trim().parse().ok());
    let has_source = mixer::find(0, SOURCE).is_some();
    // refused while something plays through the card: tried again every second
    let mut on_air = false;
    if let Ok(r) = &radio {
        let _ = r.set_muted(false);
        let _ = r.set_volume(15);
        // the last station, else the start of the common (87.5-108 MHz) band
        let _ = r.tune(saved.unwrap_or(87.5));
        if has_source {
            on_air = mixer::set(0, SOURCE, "FM").is_ok();
        }
    }
    // the card's where the radio goes through the card, as the volume keys set that one
    let card = mixer::volume(0).filter(|_| has_source);
    let (mut volume, low, high) = match &card {
        Some(Control { kind: Kind::Integer { min, max }, value, .. }) => (*value, *min, *max),
        _ => (15, 0, 15),
    };
    let mut news = News::new();
    let mut route = mixer::find(0, ROUTE);
    let mut seeking: Option<bool> = None;
    let mut freq = radio.as_ref().ok().and_then(|r| r.frequency().ok()).unwrap_or(0.0);
    let mut signal = radio.as_ref().map(|r| r.signal()).unwrap_or_default();

    let mut recorder: Option<Recorder> = None;
    let mut message = String::new();

    App::new()?.tick(Duration::from_millis(1000)).run(|f: &mut Frame| {
        f.header("FM radio");
        let t = f.theme();
        let r = match &radio {
            Ok(r) => r,
            Err(e) => {
                f.label(2, 4, &format!("{DEVICE}: {e}"), t.bad);
                return Flow::Continue;
            }
        };
        if has_source && !on_air && f.event == fbshell_sdk::ui::Event::Tick {
            on_air = mixer::set(0, SOURCE, "FM").is_ok();
        }
        // a seek blocks: it was drawn as "Seeking" in the frame before, run it now
        if let Some(up) = seeking.take() {
            let _ = r.seek(up);
            freq = r.frequency().unwrap_or(freq);
            let _ = fs::create_dir_all(config().rsplit_once('/').unwrap().0);
            let _ = fs::write(config(), format!("{freq:.2}\n"));
        }
        signal = r.signal();

        let text = format!("{freq:.1}");
        let w = Frame::big_text_width(&text);
        f.big_text((40 - w) / 2 - 2, 2, &text, t.fg);
        f.label((40 + w) / 2 - 1, 6, "MHz", t.dim);

        // signal: ten steps
        let bars = (signal.strength as usize + 5) / 10;
        f.label(4, 7, "Signal", t.dim);
        f.label(11, 7, &format!("{}{}", "|".repeat(bars), ".".repeat(10 - bars)), t.good);
        f.label(23, 7, if signal.stereo { "stereo" } else { "mono" }, t.dim);

        let mut retune = None;
        let row = Rect::new(2, 9, 36, 3).columns(2, 2);
        if f.button(row[0], "<< Seek") {
            seeking = Some(false);
        }
        if f.button(row[1], "Seek >>") {
            seeking = Some(true);
        }
        let row = Rect::new(2, 13, 36, 3).columns(if has_source { 3 } else { 2 }, 2);
        if f.button(row[0], "- 0.1") {
            retune = Some(freq - 0.1);
        }
        if has_source {
            let label = match &recorder {
                Some(r) if r.stopping() => "Saving",
                Some(_) => "Stop",
                None => "Record",
            };
            if f.button(row[1], label) {
                match &recorder {
                    Some(r) => r.stop(),
                    None => match record(freq) {
                        Ok(r) => recorder = Some(r),
                        Err(e) => message = format!("Cannot record: {e}"),
                    },
                }
            }
        }
        if f.button(row[row.len() - 1], "+ 0.1") {
            retune = Some(freq + 0.1);
        }
        if let Some(r) = recorder.take_if(|r| r.finished()) {
            message = r.error().unwrap_or_else(|| format!("Saved, {}", time(r.seconds())));
        }
        if let Some(mhz) = retune {
            let _ = r.tune(mhz);
            freq = r.frequency().unwrap_or(mhz);
            let _ = fs::create_dir_all(config().rsplit_once('/').unwrap().0);
            let _ = fs::write(config(), format!("{freq:.2}\n"));
        }
        if let (Some(_), Some((false, v))) = (&card, news.get()) {
            volume = v;
        }
        f.label(2, 17, "Volume", t.dim);
        if f.slider(Rect::new(9, 17, 29, 1), &mut volume, low, high) {
            let _ = match &card {
                Some(c) => mixer::set(0, &c.name, &volume.to_string()),
                None => r.set_volume(volume as i32),
            };
        }
        // output: the card's route control (Speaker / Headphones on the P1i)
        if let Some(rc) = &mut route {
            if let Kind::Enumerated { items } = rc.kind.clone() {
                let outputs = mixer::outputs(&items);
                let cols = Rect::new(2, 19, 36, 2).columns(outputs.len().max(1) as u16, 2);
                for ((i, name), rect) in outputs.into_iter().zip(cols) {
                    if f.toggle(rect, name, rc.value == i as i64) && mixer::set(0, ROUTE, name).is_ok() {
                        rc.value = i as i64;
                    }
                }
            }
        }
        if seeking.is_some() {
            f.label_centered(Rect::new(0, 22, 40, 1), "Seeking...", t.fg);
            f.request_frame();
        } else if !has_source {
            f.label_centered(Rect::new(0, 22, 40, 1), "no FM audio path on this card", t.dim);
        } else if !on_air {
            f.label_centered(Rect::new(0, 22, 40, 1), "Another app is using the sound", t.bad);
        } else if let Some(r) = &recorder {
            f.label_centered(Rect::new(0, 22, 40, 1), &format!("Recording {}", time(r.seconds())), t.bad);
        } else {
            f.label_centered(Rect::new(0, 22, 40, 1), &fit(&message, 38), t.fg);
        }
        Flow::Continue
    })?;
    // ends a recording: the source cannot be changed during one
    drop(recorder);
    if let Ok(r) = &radio {
        let _ = r.set_muted(true);
    }
    if has_source {
        let _ = mixer::set(0, SOURCE, "PCM");
    }
    Ok(())
}

//! Display backlight (/sys/class/backlight) and LEDs (/sys/class/leds).

use std::fs;
use std::io;
use std::path::PathBuf;

fn read_u32(p: &PathBuf) -> Option<u32> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// A brightness file with its maximum, as backlights and LEDs both have.
pub struct Brightness {
    dir: PathBuf,
    pub max: u32,
}

impl Brightness {
    fn open(dir: PathBuf) -> Option<Brightness> {
        let max = read_u32(&dir.join("max_brightness"))?;
        Some(Brightness { dir, max })
    }

    pub fn name(&self) -> String {
        self.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn get(&self) -> u32 {
        read_u32(&self.dir.join("brightness")).unwrap_or(0)
    }

    pub fn set(&self, value: u32) -> io::Result<()> {
        fs::write(self.dir.join("brightness"), value.min(self.max).to_string())
    }
}

pub type Backlight = Brightness;
pub type Led = Brightness;

fn entries(class: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(format!("/sys/class/{class}"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

impl Brightness {
    /// The display backlight (the first one).
    pub fn backlight() -> Option<Backlight> {
        entries("backlight").into_iter().find_map(Brightness::open)
    }

    /// The first LED whose name contains one of `names` (e.g. "torch", "flash").
    pub fn led(names: &[&str]) -> Option<Led> {
        entries("leds")
            .into_iter()
            .filter(|p| {
                let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                names.iter().any(|w| n.contains(w))
            })
            .find_map(Brightness::open)
    }
}

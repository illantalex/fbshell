//! Device access for apps, through the standard Linux interfaces (sysfs, ALSA, V4L2,
//! wpa_supplicant, BlueALSA), so that apps work on any phone that has the hardware.

pub mod bluetooth;
pub mod camera;
pub mod mixer;
pub mod opus;
pub mod power;
pub mod radio;
pub mod sound;
pub mod storage;
pub mod sysfs;
pub mod timezone;
pub mod volume;
pub mod wifi;

pub use sysfs::{Backlight, Led};

use std::process::Command;

/// Run a helper program; its standard output if it succeeded.
pub(crate) fn run(prog: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(prog).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

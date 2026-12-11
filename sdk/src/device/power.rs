//! Power: commands for power off and reboot, and booting a kernel with kexec (e.g. the same
//! Linux again, or with another device tree).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A kernel in /boot to kexec, with a device tree.
#[derive(Clone, Debug)]
pub struct KexecTarget {
    pub kernel: PathBuf,
    pub dtb: Option<PathBuf>,
}

impl KexecTarget {
    /// The device tree's name ("pnx4008-p1i-host"), or the kernel's.
    pub fn name(&self) -> String {
        let p = self.dtb.as_ref().unwrap_or(&self.kernel);
        p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// The kernels kexec could boot: /boot/zImage (or the first vmlinuz*) with each /boot/*.dtb,
/// or alone if there is no device tree.
pub fn kexec_targets() -> Vec<KexecTarget> {
    let Ok(dir) = fs::read_dir("/boot") else { return Vec::new() };
    let mut files: Vec<PathBuf> = dir.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(kernel) = files
        .iter()
        .find(|p| name(p) == "zImage")
        .or_else(|| files.iter().find(|p| name(p).starts_with("vmlinuz")))
        .cloned()
    else {
        return Vec::new();
    };
    let dtbs: Vec<PathBuf> = files.into_iter().filter(|p| name(p).ends_with(".dtb")).collect();
    if dtbs.is_empty() {
        return vec![KexecTarget { kernel, dtb: None }];
    }
    dtbs.into_iter().map(|d| KexecTarget { kernel: kernel.clone(), dtb: Some(d) }).collect()
}

fn check(status: io::Result<std::process::ExitStatus>, what: &str) -> io::Result<()> {
    if status?.success() {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::Other, format!("{what} failed")))
    }
}

/// Load `t` and jump into it: the file systems are synced and the root remounted read-only
/// first (no init system involved, as kexec-tools' own reboot hook may be absent). Does not
/// return on success.
pub fn kexec(t: &KexecTarget) -> io::Result<()> {
    let mut load = Command::new("kexec");
    load.arg("-l").arg(&t.kernel);
    if let Some(d) = &t.dtb {
        load.arg(format!("--dtb={}", d.display()));
    }
    check(load.status(), "kexec -l")?;
    unsafe { libc::sync() };
    let _ = Command::new("mount").args(["-o", "remount,ro", "/"]).status();
    unsafe { libc::sync() };
    check(Command::new("kexec").arg("-e").status(), "kexec -e")
}

/// Run a power command (e.g. "poweroff", "reboot") through the shell.
pub fn run(command: &str) -> io::Result<()> {
    unsafe { libc::sync() };
    check(Command::new("/bin/sh").args(["-c", command]).status(), command)
}

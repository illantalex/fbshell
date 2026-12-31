//! Where apps keep what they record: the memory card, else the home folder.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const CARD: &str = "/media/card";

/// `name` on the card if there is one, in the home folder otherwise.
pub fn folder(name: &str) -> PathBuf {
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    if mounts.lines().any(|l| l.split(' ').nth(1) == Some(CARD)) {
        return Path::new(CARD).join(name);
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(name)
}

/// Bytes still free where `folder` is, or will be.
pub fn free(folder: &Path) -> Option<u64> {
    let existing = folder.ancestors().find(|p| p.exists())?;
    let c = CString::new(existing.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)] // 32 bits on some machines
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

//! Time zone: /etc/localtime as a link into /usr/share/zoneinfo.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;

const ZONEINFO: &str = "/usr/share/zoneinfo";

/// The current zone, e.g. "Europe/Berlin".
pub fn current() -> Option<String> {
    let target = fs::read_link("/etc/localtime").ok()?;
    let s = target.to_string_lossy().into_owned();
    Some(s.split("zoneinfo/").nth(1).unwrap_or(&s).to_string())
}

/// Entries under a zoneinfo directory ("" for the top: regions such as "Europe"); zones
/// are files, regions directories. Sorted, without the database's own files.
pub fn list(dir: &str) -> Vec<(String, bool)> {
    let base = Path::new(ZONEINFO).join(dir);
    let mut v: Vec<(String, bool)> = fs::read_dir(&base)
        .map(|d| {
            d.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let first = name.chars().next()?;
                    // zone names start with a capital; skip posix/, right/, *.tab, ...
                    if !first.is_ascii_uppercase() || name.contains('.') || name == "Factory" {
                        return None;
                    }
                    Some((name, e.path().is_dir()))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Make `zone` (e.g. "Europe/Berlin") the local time zone.
pub fn set(zone: &str) -> io::Result<()> {
    let path = Path::new(ZONEINFO).join(zone);
    if !path.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("no zone {zone}")));
    }
    let tmp = "/etc/.localtime.fbshell";
    let _ = fs::remove_file(tmp);
    symlink(&path, tmp)?;
    fs::rename(tmp, "/etc/localtime")?;
    let _ = fs::write("/etc/timezone", format!("{zone}\n"));
    Ok(())
}

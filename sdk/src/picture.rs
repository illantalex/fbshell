//! Pictures over an app's cells, such as a camera's viewfinder: the pixels go to fbshell
//! through a file in /dev/shm, announced with an escape sequence (see fbshell's
//! src/picture.rs). fbshell answers each one ([`Event::Shown`](crate::ui::Event::Shown)) when
//! it is on the display, so without an answer nobody sees the app at the moment. Other
//! terminals never answer.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub struct Picture {
    file: File,
    path: PathBuf,
    seq: u32,
}

impl Picture {
    pub fn new() -> io::Result<Picture> {
        // what killed programs have left
        for e in fs::read_dir("/dev/shm")?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let pid = name.strip_prefix("fbshell-").and_then(|p| p.parse::<u32>().ok());
            if pid.is_some_and(|p| !Path::new(&format!("/proc/{p}")).exists()) {
                let _ = fs::remove_file(e.path());
            }
        }
        let path = PathBuf::from(format!("/dev/shm/fbshell-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        Ok(Picture { file, path, seq: 0 })
    }

    /// Show `px` (0x00RRGGBB, `width` of them a row) with its top left corner at a cell. Only
    /// when the picture before has been answered; returns the number of this one's answer.
    pub fn show(&mut self, col: u16, row: u16, width: usize, px: &[u32]) -> io::Result<u32> {
        let bytes = unsafe { std::slice::from_raw_parts(px.as_ptr() as *const u8, px.len() * 4) };
        self.file.write_all_at(bytes, 0)?;
        self.seq = self.seq.wrapping_add(1);
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        let height = px.len() / width.max(1);
        let mut out = io::stdout().lock();
        write!(out, "\x1b]7707;{name};{col};{row};{width};{height};{}\x07", self.seq)?;
        out.flush()?;
        Ok(self.seq)
    }

    pub fn hide(&mut self) -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(b"\x1b]7707;\x07")?;
        out.flush()
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        let _ = self.hide();
        let _ = fs::remove_file(&self.path);
    }
}

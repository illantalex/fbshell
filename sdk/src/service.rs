//! For an app with a service in the background: requests over a socket (one line with fields
//! separated by tabs, answered by "ok ..." or "error ..."), and files that the app watches.

use crate::device::sysfs::Brightness;
use crate::text::escape;
use crate::ui::Waker;
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

/// The app's side: a request, and the answer without its "ok"
pub fn ask(socket: &Path, request: &[&str]) -> Result<String, String> {
    let mut c = UnixStream::connect(socket).map_err(|_| "the service is not running".to_string())?;
    // tabs and line ends in the fields would break the line
    let line = request.iter().map(|f| escape(f)).collect::<Vec<_>>().join("\t") + "\n";
    c.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut answer = String::new();
    c.read_to_string(&mut answer).map_err(|e| e.to_string())?;
    match answer.trim_end().split_once(' ').unwrap_or((answer.trim_end(), "")) {
        ("ok", s) => Ok(s.into()),
        ("error", s) => Err(s.into()),
        _ => Err("the service ended".into()),
    }
}

/// A file descriptor that is readable when something happened in this folder
pub fn watch(folder: &Path, what: u32) -> i32 {
    let name = CString::new(folder.as_os_str().as_bytes()).unwrap_or_default();
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        libc::inotify_add_watch(fd, name.as_ptr(), what);
        fd
    }
}

/// The file names in what inotify gave
pub fn watched(mut events: &[u8]) -> Vec<Vec<u8>> {
    const HEAD: usize = 16;
    let mut v = Vec::new();
    while events.len() >= HEAD {
        let len = u32::from_ne_bytes(events[12..HEAD].try_into().unwrap()) as usize;
        let Some(name) = events.get(HEAD..HEAD + len) else { break };
        v.push(name.iter().copied().take_while(|b| *b != 0).collect());
        events = &events[HEAD + len..];
    }
    v
}

/// Wakes the app when one of these files in the folder has been written
pub fn wake_for(folder: &Path, wanted: impl Fn(&[u8]) -> bool + Send + 'static, waker: Waker) {
    let (fd, folder) = (watch(folder, libc::IN_MODIFY | libc::IN_MOVED_TO), folder.to_path_buf());
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            if fd < 0 || unsafe { libc::poll(&mut p, 1, -1) } < 0 {
                eprintln!("cannot watch {}", folder.display());
                return;
            }
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }.max(0) as usize;
            if watched(&buf[..n]).iter().any(|n| wanted(n)) {
                waker.wake();
            }
        }
    });
}

/// Once, for a second, where there is a vibrator
pub fn vibrate() {
    if let Some(v) = Brightness::led(&["vibrator"]) {
        thread::spawn(move || {
            if v.set(1).is_ok() {
                thread::sleep(Duration::from_secs(1));
                let _ = v.set(0);
            }
        });
    }
}

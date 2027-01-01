//! The service: the only one that talks to the modem and writes the store. It copies what is in
//! the modem's memory, waits for new messages and sends. It deletes in the modem only what is on
//! the phone's own storage, and only when told to (the app's "Free the modem's memory", and the
//! option "keep-empty").
//!
//! The app asks over a socket: one line with fields separated by tabs, the answer is one line,
//! "ok ..." or "error ...".

use crate::pdu;
use crate::port::{candidates, Fault, Port};
use crate::store::{escape, key, unescape, Entry, State, Writer};
use fbshell_sdk::device::sysfs::Brightness;
use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const CONF: &str = "/etc/fbshell/messages.conf";
const SHORT: Duration = Duration::from_secs(5);
/// The modem reads its whole memory for a list
const LIST: Duration = Duration::from_secs(30);
/// The network has this long to take a message, in seconds
const SEND: u64 = 70;
/// Should a notification get lost
const LOOK_AGAIN: Duration = Duration::from_secs(600);

pub struct Paths {
    pub store: PathBuf,
    pub socket: PathBuf,
    /// what fbshell's status bar and the app look at
    pub status: PathBuf,
    port: Option<PathBuf>,
    send: Duration,
}

impl Paths {
    pub fn new() -> Paths {
        let env = |name: &str| std::env::var_os(format!("FBSHELL_MESSAGES_{name}")).map(PathBuf::from);
        let run = env("RUN").unwrap_or("/run".into());
        let conf = fs::read_to_string(CONF).unwrap_or_default();
        let port = conf.lines().filter_map(|l| l.split_once('=')).find(|(n, _)| n.trim() == "port").map(|(_, v)| v.trim().into());
        Paths {
            store: env("DIR").unwrap_or("/var/lib/fbshell/messages".into()).join("messages"),
            socket: run.join("fbshell-messages.sock"),
            status: run.join("fbshell-messages"),
            port: env("PORT").or(port),
            send: Duration::from_secs(env("SEND").and_then(|s| s.to_str()?.parse().ok()).unwrap_or(SEND)),
        }
    }

    fn ports(&self) -> Vec<PathBuf> {
        self.port.clone().map_or_else(candidates, |p| if p.exists() { vec![p] } else { vec![] })
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
struct Status {
    /// none, silent, sim or ready
    modem: &'static str,
    /// the memory for received messages
    used: usize,
    total: usize,
    /// messages in the modem that are on the phone too
    copied: usize,
}

pub struct Service {
    w: Writer,
    paths: Paths,
    port: Option<Port>,
    status: Status,
    /// the modem's memories, the one for received messages first
    memories: Vec<String>,
    /// what is where in the modem: memory and place, and the message's key
    there: HashMap<(String, u32), u64>,
    written: String,
}

/// The words between quotes and the numbers of a line like `+CPMS: "SM",0,20,"ME",3,180`
fn fields(line: &str) -> Vec<String> {
    line.split_once(": ").map_or("", |x| x.1).split(',').map(|f| f.trim().trim_matches('"').to_string()).collect()
}

fn now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn say(f: Fault) -> String {
    match f {
        Fault::Refused(s) => s,
        Fault::Silent => "the modem does not answer".into(),
        Fault::Gone => "the modem is gone".into(),
    }
}

/// For the storage's errors
fn full(e: io::Error) -> String {
    format!("the phone cannot store it: {e}")
}

impl Service {
    fn new(paths: Paths) -> io::Result<Service> {
        let mut w = Writer::open(&paths.store)?;
        let cut: Vec<u32> = w.store.entries.iter().filter(|(_, e)| e.state == State::Sending).map(|(id, _)| *id).collect();
        if !cut.is_empty() {
            w.set(&cut, State::Unknown)?;
        }
        let status = Status { modem: "none", ..Status::default() };
        Ok(Service { w, paths, port: None, status, memories: Vec::new(), there: HashMap::new(), written: String::new() })
    }

    fn publish(&mut self) {
        let s = &self.status;
        let text = format!(
            "modem={}\nunread={}\nused={}\ntotal={}\ncopied={}\npid={}\n",
            s.modem,
            self.w.store.unread(),
            s.used,
            s.total,
            s.copied,
            std::process::id()
        );
        if text == self.written {
            return;
        }
        let new = self.paths.status.with_extension("new");
        if fs::write(&new, &text).and_then(|_| fs::rename(&new, &self.paths.status)).is_ok() {
            self.written = text;
        }
    }

    fn lose(&mut self, modem: &'static str) {
        self.port = None;
        // gone, but its port is still there: try again
        let modem = if modem == "none" && !self.paths.ports().is_empty() { "silent" } else { modem };
        self.there.clear();
        self.status = Status { modem, ..Status::default() };
    }

    fn command(&mut self, c: &str, wait: Duration) -> Result<Vec<String>, Fault> {
        let r = self.port.as_mut().ok_or(Fault::Gone)?.command(c, wait);
        if r == Err(Fault::Gone) {
            self.lose("none");
        }
        r
    }

    /// Look for a modem that answers, and get it ready
    fn connect(&mut self) {
        let ports = self.paths.ports();
        self.lose("none");
        for p in ports {
            let Ok(port) = Port::open(&p) else { continue };
            self.port = Some(port);
            // the first one may end a half command of somebody else
            if (0..3).any(|_| self.command("AT", Duration::from_secs(1)).is_ok()) {
                match self.prepare() {
                    Ok(()) => return,
                    Err(f) => eprintln!("{}: {}", p.display(), say(f)),
                }
            }
            if self.status.modem == "sim" {
                self.port = None;
                return;
            }
            self.lose("silent");
        }
    }

    fn prepare(&mut self) -> Result<(), Fault> {
        self.command("ATE0", SHORT)?;
        let _ = self.command("AT+CMEE=2", SHORT);
        // right after switching on the SIM is not ready yet
        if !self.command("AT+CPIN?", SHORT).unwrap_or_default().iter().any(|l| l.contains("READY")) {
            self.status.modem = "sim";
            return Err(Fault::Refused("the SIM is not ready".into()));
        }
        self.command("AT+CMGF=0", SHORT)?;
        // store new ones and say so
        self.command("AT+CNMI=2,1,0,0,0", SHORT)?;
        let memories = self.command("AT+CPMS?", LIST)?;
        let f = fields(memories.first().map_or("", |l| l));
        let received = f.get(6).cloned().unwrap_or("SM".into());
        self.memories = vec![received];
        // the SIM too, and where it reads from now
        for m in ["SM".to_string(), f.first().cloned().unwrap_or_default()] {
            if !m.is_empty() && !self.memories.contains(&m) {
                self.memories.push(m);
            }
        }
        self.copy().map(|n| println!("modem ready, {n} new messages"))?;
        self.status.modem = "ready";
        Ok(())
    }

    /// Everything in the modem that is not here yet; how many that were
    fn copy(&mut self) -> Result<usize, Fault> {
        let mut new = 0;
        self.there.clear();
        // the one for received messages last: it stays selected
        for m in self.memories.clone().iter().rev() {
            if let Err(f) = self.command(&format!("AT+CPMS=\"{m}\""), LIST) {
                match f {
                    Fault::Refused(_) => continue,
                    f => return Err(f),
                }
            }
            let lines = self.command("AT+CMGL=4", LIST)?;
            new += self.take(m, &lines)?;
        }
        self.count()?;
        Ok(new)
    }

    fn count(&mut self) -> Result<(), Fault> {
        let lines = self.command("AT+CPMS?", LIST)?;
        let f = fields(lines.first().map_or("", |l| l));
        let n = |i: usize| f.get(i).and_then(|v| v.parse().ok()).unwrap_or(0);
        (self.status.used, self.status.total) = (n(7), n(8));
        self.status.copied = self.there.keys().filter(|k| Some(&k.0) == self.memories.first()).count();
        Ok(())
    }

    /// The answers of AT+CMGL (`+CMGL: place,state,...`) and, with the place in front, AT+CMGR
    fn take(&mut self, memory: &str, lines: &[String]) -> Result<usize, Fault> {
        let mut new: Vec<Entry> = Vec::new();
        let mut last = None;
        for pair in lines.windows(2).filter(|p| p[0].starts_with("+CMGL:")) {
            let f = fields(&pair[0]);
            let (Some(Ok(place)), Some(Ok(state))) = (f.first().map(|v| v.parse()), f.get(1).map(|v| v.parse::<u8>())) else { continue };
            let pdu = pair[1].as_str();
            // an answer that got mixed up: better not seen than taken for complete
            if pdu.len() < 20 || pdu.len() % 2 != 0 || !pdu.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let k = key(pdu);
            self.there.insert((memory.into(), place), k);
            if self.w.store.knows(k) || new.iter().any(|e| e.key == k) {
                continue;
            }
            let (number, text, time, part) = match pdu::decode(pdu) {
                Ok(m) => (m.number, m.text, m.time, m.part),
                // kept as it is, as the modem's copy may be deleted
                Err(e) => ("?".into(), format!("[{e}: {pdu}]"), None, None),
            };
            let time = time.or(last).unwrap_or_else(now);
            last = Some(time);
            let state = [State::New, State::Read, State::Failed, State::Sent][state.min(3) as usize];
            new.push(Entry { key: k, out: matches!(state, State::Failed | State::Sent), state, time, part, number, text });
        }
        if !new.is_empty() {
            if let Err(e) = self.w.add(&new) {
                self.there.clear();
                return Err(Fault::Refused(full(e)));
            }
        }
        if self.w.store.option("keep-empty", false) {
            self.free(memory)?;
        }
        Ok(new.len())
    }

    /// Delete in one of the modem's memories what is known to be on the phone
    fn free(&mut self, memory: &str) -> Result<usize, Fault> {
        let mut places: Vec<u32> =
            self.there.iter().filter(|((m, _), k)| m == memory && self.w.store.knows(**k)).map(|((_, p), _)| *p).collect();
        places.sort();
        for p in &places {
            self.command(&format!("AT+CMGD={p}"), LIST)?;
            self.there.remove(&(memory.to_string(), *p));
        }
        Ok(places.len())
    }

    /// What the modem said by itself
    fn news(&mut self) -> Result<(), Fault> {
        let Some(port) = &mut self.port else { return Ok(()) };
        port.listen()?;
        let mut new = 0;
        while let Some(line) = self.port.as_mut().and_then(|p| p.news.pop_front()) {
            if let Some(what) = line.strip_prefix("+CMTI: ") {
                let (memory, place) = what.split_once(',').unwrap_or((what, ""));
                let memory = memory.trim_matches('"').to_string();
                let lines = if self.memories.first() == Some(&memory) { self.command(&format!("AT+CMGR={place}"), SHORT).ok() } else { None };
                new += match lines.as_deref() {
                    Some([head, pdu, ..]) if head.starts_with("+CMGR:") => {
                        let head = head.replacen("+CMGR: ", &format!("+CMGL: {place},"), 1);
                        self.take(&memory, &[head, pdu.clone()])?
                    }
                    _ => self.copy()?,
                };
            }
        }
        if new > 0 {
            self.count()?;
            if self.w.store.option("vibrate", true) {
                vibrate();
            }
        }
        Ok(())
    }

    /// The modem may have been switched off in between: its memory is the same, its answers tell
    fn look(&mut self) {
        let r = self.news().and_then(|_| self.copy().map(drop));
        if let Err(f) = r {
            eprintln!("{}", say(f));
            self.lose("silent");
        }
    }

    fn send(&mut self, number: &str, text: &str) -> Result<String, String> {
        let number = pdu::number(number).ok_or("this is not a number")?;
        if text.trim().is_empty() {
            return Err("there is no text".into());
        }
        if self.status.modem != "ready" {
            return Err("the modem is not ready".into());
        }
        let (count, _) = pdu::size(text);
        if count > 10 {
            return Err(format!("too long: {count} messages"));
        }
        let entry = Entry { key: 0, out: true, state: State::Sending, time: now(), part: None, number: number.clone(), text: text.into() };
        let id = self.w.add(&[entry]).map_err(full)?;
        for (i, (hex, len)) in pdu::encode(&number, text, id as u8).iter().enumerate() {
            let port = self.port.as_mut().ok_or("the modem is gone")?;
            let Err(f) = port.message(&format!("AT+CMGS={len}"), hex, self.paths.send) else { continue };
            // never by itself once more: it costs money
            let (state, more) = match (&f, port.given) {
                (Fault::Refused(_), _) | (_, false) => (State::Failed, ""),
                _ => (State::Unknown, ", so it may have been sent"),
            };
            if f == Fault::Gone {
                self.lose("none");
            }
            let _ = self.w.set(&[id], state);
            let which = if count > 1 { format!(" (part {} of {count})", i + 1) } else { String::new() };
            return Err(format!("{}{more}{which}", say(f)));
        }
        self.w.set(&[id], State::Sent).map_err(full)?;
        Ok(format!("{id}"))
    }

    fn delete(&mut self, ids: &[u32]) -> Result<String, String> {
        let keys: Vec<u64> = ids.iter().filter_map(|id| self.w.store.entries.get(id)).map(|e| e.key).filter(|k| *k != 0).collect();
        self.w.delete(ids).map_err(full)?;
        // and in the modem, where it takes up room: only if it is still the same one
        let places: Vec<(String, u32)> = self.there.iter().filter(|(_, k)| keys.contains(k)).map(|(p, _)| p.clone()).collect();
        for (memory, place) in places {
            if self.memories.first() != Some(&memory) {
                continue;
            }
            let there = self.command(&format!("AT+CMGR={place}"), SHORT).unwrap_or_default();
            if there.get(1).is_some_and(|p| keys.contains(&key(p))) && self.command(&format!("AT+CMGD={place}"), SHORT).is_ok() {
                self.there.remove(&(memory, place));
            }
        }
        let _ = self.count();
        Ok(String::new())
    }

    fn act(&mut self, line: &str) -> Result<String, String> {
        let f: Vec<&str> = line.split('\t').collect();
        let ids = |s: &str| s.split(',').map(|i| i.parse().map_err(|_| "not a message".to_string())).collect::<Result<Vec<u32>, _>>();
        match f[..] {
            ["send", number, text] => self.send(number, &unescape(text)),
            ["read", list] => {
                let list = ids(list)?;
                let new = |id: &u32| self.w.store.entries.get(id).is_some_and(|e| e.state == State::New);
                let list: Vec<u32> = list.into_iter().filter(new).collect();
                self.w.set(&list, State::Read).map(|_| String::new()).map_err(full)
            }
            ["delete", list] => self.delete(&ids(list)?),
            ["name", number, name] => self.w.rename(number, &unescape(name)).map(|_| String::new()).map_err(full),
            ["option", name @ ("keep-empty" | "vibrate"), value @ ("0" | "1")] => {
                self.w.set_option(name, value == "1").map(|_| String::new()).map_err(full)
            }
            ["free"] => {
                // what is there now, not what was there at the last look
                self.copy().map_err(say)?;
                let mut n = 0;
                for m in self.memories.clone().iter().rev() {
                    self.command(&format!("AT+CPMS=\"{m}\""), LIST).map_err(say)?;
                    n += self.free(m).map_err(say)?;
                }
                self.count().map_err(say)?;
                Ok(format!("{n}"))
            }
            _ => Err("unknown request".into()),
        }
    }

    fn serve(&mut self, c: UnixStream) {
        let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = c.set_write_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        if BufReader::new((&c).take(65536)).read_line(&mut line).is_err() || !line.ends_with('\n') {
            return;
        }
        let answer = match self.act(line.trim_end_matches('\n')) {
            Ok(s) => format!("ok {s}\n"),
            Err(s) => format!("error {s}\n"),
        };
        self.publish();
        let _ = (&c).write_all(answer.as_bytes());
    }
}

fn vibrate() {
    if let Some(v) = Brightness::led(&["vibrator"]) {
        std::thread::spawn(move || {
            if v.set(1).is_ok() {
                std::thread::sleep(Duration::from_secs(1));
                let _ = v.set(0);
            }
        });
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

pub fn run() -> io::Result<()> {
    let paths = Paths::new();
    if UnixStream::connect(&paths.socket).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AddrInUse, "the service is running already"));
    }
    let _ = fs::remove_file(&paths.socket);
    let listener = UnixListener::bind(&paths.socket)?;
    fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;
    let mut s = Service::new(paths)?;
    let dev = watch(s.paths.port.as_deref().and_then(Path::parent).unwrap_or(Path::new("/dev")), libc::IN_CREATE);
    s.publish();
    s.connect();
    let mut wait = Duration::from_secs(5);
    loop {
        s.publish();
        // without a modem nothing wakes the phone
        let timeout = match s.status.modem {
            _ if s.port.as_ref().is_some_and(|p| !p.news.is_empty()) => 0,
            "ready" => LOOK_AGAIN.as_millis() as i32,
            "none" => -1,
            _ => wait.as_millis() as i32,
        };
        let port = s.port.as_ref().map_or(-1, Port::fd);
        let mut p = [listener.as_raw_fd(), port, dev].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        let n = unsafe { libc::poll(p.as_mut_ptr(), 3, timeout) };
        if n < 0 {
            continue;
        }
        if p[1].revents != 0 || timeout == 0 {
            if let Err(f) = s.news() {
                eprintln!("{}", say(f));
                s.lose("none");
                s.publish();
            }
        }
        if p[2].revents != 0 {
            while unsafe { libc::read(dev, [0u8; 4096].as_mut_ptr().cast(), 4096) } > 0 {}
            if s.port.is_none() && !s.paths.ports().is_empty() {
                // the other ports follow, and the modem needs a moment
                std::thread::sleep(Duration::from_secs(1));
                wait = Duration::from_secs(5);
                s.connect();
            }
        } else if n == 0 && timeout != 0 {
            if s.status.modem == "ready" {
                s.look();
            } else {
                s.connect();
                wait = (wait * 2).min(Duration::from_secs(60));
            }
        }
        if p[0].revents != 0 {
            if let Ok((c, _)) = listener.accept() {
                s.serve(c);
            }
        }
    }
}

/// The app's side: a request, and the answer without its "ok"
pub fn ask(socket: &Path, request: &[&str]) -> Result<String, String> {
    let mut c = UnixStream::connect(socket).map_err(|_| "the message service is not running".to_string())?;
    // tabs and line ends in the fields would break the line
    let line = request.iter().map(|f| escape(f)).collect::<Vec<_>>().join("\t") + "\n";
    c.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut answer = String::new();
    c.read_to_string(&mut answer).map_err(|e| e.to_string())?;
    match answer.trim_end().split_once(' ').unwrap_or((answer.trim_end(), "")) {
        ("ok", s) => Ok(s.into()),
        ("error", s) => Err(s.into()),
        _ => Err("the message service ended".into()),
    }
}

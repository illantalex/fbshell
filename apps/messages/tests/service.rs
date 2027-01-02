//! The service with a pretend modem on a pseudo terminal.

#[allow(dead_code)]
#[path = "../src/pdu.rs"]
mod pdu;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Modem {
    /// place: state and PDU, in "ME"
    me: BTreeMap<u32, (u8, String)>,
    sent: Vec<String>,
    log: Vec<String>,
    /// what to do with the next messages to send: "" takes them
    fault: String,
    /// comes when this command is asked for
    surprise: Option<(String, String)>,
    /// to say by itself
    say: Vec<String>,
    /// of its battery in mV, 0: it does not know AT+CBC
    battery: u32,
    quit: bool,
}

struct Phone {
    dir: PathBuf,
    port: PathBuf,
    modem: Arc<Mutex<Modem>>,
    child: Option<Child>,
}

impl Modem {
    fn store(&mut self, state: u8, pdu: &str) -> u32 {
        let place = (1..).find(|p| !self.me.contains_key(p)).unwrap();
        self.me.insert(place, (state, pdu.into()));
        place
    }

    fn answer(&mut self, c: &str, read_from: &mut String) -> String {
        self.log.push(c.into());
        let mut extra = String::new();
        if self.surprise.as_ref().is_some_and(|s| c.starts_with(&s.0)) {
            let pdu = self.surprise.take().unwrap().1;
            let place = self.store(0, &pdu);
            extra = format!("\r\n+CMTI: \"ME\",{place}\r\n");
        }
        let body = match c {
            "AT" | "ATE0" | "AT+CMEE=2" | "AT+CMGF=0" | "AT+CNMI=2,1,0,0,0" => String::new(),
            "AT+CBC" if self.battery > 0 => format!("+CBC: {:.3}V\r\n", self.battery as f32 / 1000.0),
            "AT+CPOF" => {
                self.quit = true;
                String::new()
            }
            "AT+CPIN?" => "+CPIN: READY\r\n".into(),
            "AT+CPMS?" => format!("+CPMS: \"{read_from}\",0,20,\"ME\",{0},180,\"ME\",{0},180\r\n", self.me.len()),
            "AT+CPMS=\"ME\"" | "AT+CPMS=\"SM\"" => {
                *read_from = c[9..11].into();
                format!("+CPMS: 0,20,{0},180,{0},180\r\n", self.me.len())
            }
            "AT+CMGL=4" if read_from == "SM" => String::new(),
            "AT+CMGL=4" => self.me.iter().map(|(i, (s, p))| format!("+CMGL: {i},{s},,{}\r\n{p}\r\n", p.len() / 2 - 1)).collect(),
            _ if c.starts_with("AT+CMGR=") => match self.me.get(&c[8..].parse().unwrap()) {
                Some((s, p)) => format!("+CMGR: {s},,{}\r\n{p}\r\n", p.len() / 2 - 1),
                None => return "\r\n+CMS ERROR: Invalid memory index\r\n".into(),
            },
            _ if c.starts_with("AT+CMGD=") => {
                self.me.remove(&c[8..].parse().unwrap());
                String::new()
            }
            _ => return "\r\nERROR\r\n".into(),
        };
        format!("{extra}\r\n{body}\r\nOK\r\n")
    }
}

/// A new pseudo terminal with the modem at it, by the name `port`; ends with `quit`
fn plug_in(modem: &Arc<Mutex<Modem>>, port: &Path) {
    let (mut m, mut s) = (0, 0);
    let mut name = [0 as libc::c_char; 100];
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        libc::cfmakeraw(&mut t);
        assert_eq!(libc::openpty(&mut m, &mut s, name.as_mut_ptr(), &t, std::ptr::null_mut()), 0);
        // not for the services of other tests
        for fd in [m, s] {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    std::os::unix::fs::symlink(unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_str().unwrap(), port).unwrap();
    let (mut f, slave, modem) = (unsafe { File::from_raw_fd(m) }, unsafe { File::from_raw_fd(s) }, modem.clone());
    modem.lock().unwrap().quit = false;
    std::thread::spawn(move || {
        let _slave = slave; // so that the line stays up between the service's visits
        let (mut line, mut read_from, mut message) = (Vec::new(), "SM".to_string(), false);
        loop {
            let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let n = unsafe { libc::poll(&mut p, 1, 20) };
            let mut modem = modem.lock().unwrap();
            if modem.quit {
                return;
            }
            for s in std::mem::take(&mut modem.say) {
                let _ = f.write_all(s.as_bytes());
            }
            if n <= 0 {
                continue;
            }
            let mut b = [0; 1000];
            let n = f.read(&mut b).unwrap_or(0);
            for &b in &b[..n] {
                match b {
                    0x1a if message => {
                        message = false;
                        let pdu = String::from_utf8(std::mem::take(&mut line)).unwrap();
                        let answer = match modem.fault.as_str() {
                            "" => {
                                modem.sent.push(pdu);
                                format!("\r\n+CMGS: {}\r\n\r\nOK\r\n", modem.sent.len())
                            }
                            "silent" => continue,
                            fault => format!("\r\n{fault}\r\n"),
                        };
                        let _ = f.write_all(answer.as_bytes());
                    }
                    b'\r' if !message => {
                        let c = String::from_utf8(std::mem::take(&mut line)).unwrap();
                        let answer = if c.starts_with("AT+CMGS=") {
                            modem.log.push(c);
                            message = true;
                            "\r\n> ".into()
                        } else {
                            modem.answer(&c, &mut read_from)
                        };
                        // in pieces, as they come from USB
                        for piece in answer.as_bytes().chunks(61) {
                            let _ = f.write_all(piece);
                        }
                    }
                    b => line.push(b),
                }
            }
        }
    });
}

impl Phone {
    fn new(name: &str) -> Phone {
        let dir = std::env::temp_dir().join(format!("messages-service-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let modem = Arc::new(Mutex::new(Modem::default()));
        plug_in(&modem, &dir.join("port"));
        Phone { port: dir.join("port"), dir, modem, child: None }
    }

    fn start_with(&mut self, shell: &str) {
        let c = Command::new("sh")
            .args(["-c", &format!("{shell} exec \"$0\" service"), env!("CARGO_BIN_EXE_fbshell-messages")])
            .env("FBSHELL_MESSAGES_DIR", &self.dir)
            .env("FBSHELL_MESSAGES_RUN", &self.dir)
            .env("FBSHELL_MESSAGES_PORT", &self.port)
            .env("FBSHELL_MESSAGES_SEND", "2")
            .env("FBSHELL_MESSAGES_BATTERY_MS", "100")
            .spawn()
            .unwrap();
        self.child = Some(c);
    }

    fn start(&mut self) {
        self.start_with("");
        self.wait("modem=ready");
    }

    fn status(&self) -> String {
        fs::read_to_string(self.dir.join("fbshell-messages")).unwrap_or_default()
    }

    /// Until all of these are in the status
    fn wait(&self, what: &str) {
        let end = Instant::now() + Duration::from_secs(15);
        while !what.split(' ').all(|w| self.status().lines().any(|l| l == w)) {
            assert!(Instant::now() < end, "{what} did not come: {}", self.status());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn ask(&self, request: &str) -> String {
        let mut c = UnixStream::connect(self.dir.join("fbshell-messages.sock")).unwrap();
        c.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut s = String::new();
        c.read_to_string(&mut s).unwrap();
        s.trim_end().into()
    }

    /// The status without the process, which is another one after a restart
    fn counts(&self) -> String {
        self.status().split("pid=").next().unwrap().into()
    }

    /// As a crash or an empty battery ends it
    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
            let _ = fs::remove_file(self.dir.join("fbshell-messages"));
        }
    }

    /// The lines of the store that start with this letter
    fn stored(&self, letter: &str) -> Vec<Vec<String>> {
        let text = fs::read_to_string(self.dir.join("messages")).unwrap();
        text.lines().filter(|l| l.starts_with(letter)).map(|l| l.split('\t').map(str::to_string).collect()).collect()
    }

    fn modem(&self) -> std::sync::MutexGuard<'_, Modem> {
        self.modem.lock().unwrap()
    }

    fn arrives(&self, pdu: &str) {
        let mut m = self.modem();
        let place = m.store(0, pdu);
        m.say.push(format!("\r\n+CMTI: \"ME\",{place}\r\n"));
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.kill();
        self.modem.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A received message: made from one to send, with the time instead of the modem's number
fn received(number: &str, text: &str, minute: u8, reference: u8) -> Vec<String> {
    pdu::encode(number, text, reference)
        .iter()
        .map(|(hex, _)| {
            let b: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            let address = 3 + 2 + (b[3] as usize).div_ceil(2);
            let mut v = vec![0, b[1] & 0x40];
            v.extend(&b[3..address + 2]); // address, protocol, coding
            v.extend([0x62, 0x21, 0x10, 0x21, minute / 10 | (minute % 10) << 4, 0, 0]);
            v.extend(&b[address + 2..]);
            v.iter().map(|b| format!("{b:02X}")).collect()
        })
        .collect()
}

#[test]
fn copies_a_full_memory_once() {
    let mut p = Phone::new("copies");
    let mut n = 0;
    while n < 177 {
        let text = if n % 3 == 0 { format!("Привіт {n} ").repeat(12) } else { format!("Message {n}") };
        for pdu in received(&format!("+38044000{:04}", n % 7), &text, (n % 60) as u8, n as u8) {
            p.modem().store((n % 2) as u8, &pdu);
            n += 1;
        }
    }
    p.modem().store(1, "0002000000000000000000000000"); // a delivery report
    p.start();
    let (count, unread) = (p.modem().me.len(), p.counts());
    assert_eq!(p.stored("M").len(), count);
    assert!(unread.contains(&format!("used={count}\ntotal=180\ncopied={count}\n")), "{unread}");
    assert!(p.stored("M").iter().any(|m| m[9] == "?" && m[10].contains("a delivery report: 0002")));
    // nothing was deleted, and a restart, even by a crash, copies nothing twice
    for _ in 0..2 {
        p.kill();
        p.start();
        assert_eq!(p.counts(), unread);
        assert_eq!((p.stored("M").len(), p.modem().me.len()), (count, count));
    }
    assert!(!p.modem().log.iter().any(|c| c.contains("CMGD")));
    // free it: one that comes in the middle stays there and is copied
    p.modem().surprise = Some(("AT+CMGD=9".into(), received("Info", "late", 59, 0)[0].clone()));
    assert_eq!(p.ask("free"), format!("ok {count}"));
    p.wait("used=1 copied=1");
    assert_eq!(p.modem().me.len(), 1);
    assert_eq!(p.stored("M").len(), count + 1);
}

#[test]
fn new_messages() {
    let mut p = Phone::new("new");
    p.start();
    p.arrives(&received("+380441234567", "Добрий день", 1, 0)[0]);
    p.wait("unread=1 used=1");
    for part in received("15555", &"long ".repeat(50), 2, 9).iter().rev() {
        p.arrives(part);
    }
    p.wait("unread=2 used=3");
    assert_eq!(p.ask("read\t1,2,3"), "ok");
    p.wait("unread=0");
    // with the option they leave the modem as soon as they are stored
    assert_eq!(p.ask("option\tkeep-empty\t1"), "ok");
    p.arrives(&received("Info", "third", 3, 0)[0]);
    p.wait("unread=1 used=0");
    assert_eq!(p.stored("M").len(), 4);
    // deleted here: gone there too, and it does not come back
    p.ask("option\tkeep-empty\t0");
    p.arrives(&received("Info", "fourth", 4, 0)[0]);
    p.wait("unread=2 used=1");
    assert_eq!(p.ask("delete\t5"), "ok");
    p.wait("unread=1 used=0");
    assert!(p.ask("delete\tx").starts_with("error"));
    assert!(p.ask("rm -rf\t/").starts_with("error"));
}

#[test]
fn does_not_delete_what_it_cannot_store() {
    let mut p = Phone::new("full");
    p.start();
    p.ask("option\tkeep-empty\t1");
    p.kill();
    for i in 0..5 {
        let pdu = received("Info", &format!("number {i}"), i, 0);
        p.modem().store(0, &pdu[0]);
    }
    // a storage that takes nothing more (a file size limit of 0)
    p.start_with("trap '' XFSZ; ulimit -f 0;");
    std::thread::sleep(Duration::from_secs(3));
    assert!(p.modem().log.iter().any(|c| c == "AT+CMGL=4"));
    assert_eq!(p.modem().me.len(), 5);
    assert!(!p.modem().log.iter().any(|c| c.contains("CMGD")));
    p.kill();
    p.start();
    assert_eq!((p.stored("M").len(), p.modem().me.len()), (5, 0));
}

#[test]
fn sends() {
    let mut p = Phone::new("sends");
    p.start();
    let long = "Дуже довге повідомлення\\n".repeat(8);
    assert_eq!(p.ask("send\t+38 044 123-45-67\tHello\\tyou"), "ok 1");
    assert_eq!(p.ask(&format!("send\t0441234567\t{long}")), "ok 2");
    let sent: Vec<_> = p.modem().sent.iter().map(|s| pdu::decode(s).unwrap()).collect();
    assert_eq!((sent[0].number.as_str(), sent[0].text.as_str()), ("+380441234567", "Hello?you".replace('?', "\t").as_str()));
    assert!(sent.len() > 3);
    assert_eq!(sent[1..].iter().map(|m| m.text.clone()).collect::<String>(), long.replace("\\n", "\n"));
    let states = |p: &Phone| p.stored("S").iter().map(|s| format!("{}{}", s[1], s[2])).collect::<Vec<_>>().join(" ");
    assert_eq!(states(&p), "1sent 2sent");
    // refused: failed; no answer: nobody knows. Each is tried once
    let before = p.modem().log.len();
    p.modem().fault = "+CMS ERROR: no credit".into();
    assert!(p.ask("send\t15555\tx").starts_with("error the modem refused it (CMS ERROR: no credit)"));
    p.modem().fault = "silent".into();
    assert_eq!(p.ask("send\t15555\tx"), "error the modem does not answer, so it may have been sent");
    assert_eq!(states(&p), "1sent 2sent 3failed 4unknown");
    assert_eq!(p.modem().log[before..].iter().filter(|c| c.contains("CMGS")).count(), 2);
    for bad in ["send\tOlga\tx", "send\t15555\t  ", "send\t\tx"] {
        assert!(p.ask(bad).starts_with("error"), "{bad}");
    }
    assert!(p.ask(&format!("send\t15555\t{}", "я".repeat(1000))).starts_with("error too long"));
    // killed while the network has it: unknown after the restart
    p.modem().fault = "silent".into();
    let mut c = UnixStream::connect(p.dir.join("fbshell-messages.sock")).unwrap();
    c.write_all(b"send\t15555\tcut\n").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    p.kill();
    p.start();
    assert!(states(&p).ends_with("5unknown"), "{}", states(&p));
}

#[test]
fn modem_goes_and_comes() {
    let mut p = Phone::new("goes");
    p.start();
    assert_eq!(p.ask("send\t15555\tx"), "ok 1");
    fs::remove_file(&p.port).unwrap();
    p.modem().quit = true;
    p.wait("modem=none");
    assert_eq!(p.ask("send\t15555\tx"), "error the modem is not ready");
    assert_eq!(p.ask("name\t15555\tBank"), "ok");
    // a second service does not disturb the first
    let second = Command::new(env!("CARGO_BIN_EXE_fbshell-messages"))
        .arg("service")
        .env("FBSHELL_MESSAGES_DIR", &p.dir)
        .env("FBSHELL_MESSAGES_RUN", &p.dir)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(p.ask("name\t15555\t").starts_with("ok"));
    // back at another terminal, with a message that came meanwhile; /dev has a new name
    p.modem().store(0, &received("15555", "meanwhile", 1, 0)[0]);
    plug_in(&p.modem, &p.port);
    p.wait("modem=ready unread=1");
}

#[test]
fn empty_battery() {
    let mut p = Phone::new("battery");
    p.modem().battery = 3504;
    p.start();
    p.wait("modem=ready battery_mv=3500");
    // a moment too low, as while sending
    p.modem().battery = 3390;
    p.wait("battery_mv=3390");
    p.modem().battery = 3420;
    std::thread::sleep(Duration::from_millis(500));
    p.wait("modem=ready battery_mv=3420");
    assert!(!p.modem().log.contains(&"AT+CPOF".to_string()));
    // too low: off, once, and told so
    p.modem().battery = 3399;
    p.wait("modem=low battery_mv=0");
    let off = |p: &Phone| p.modem().log.iter().filter(|c| *c == "AT+CPOF").count();
    assert_eq!(off(&p), 1);
    // it comes back by itself, twice off again, then left alone
    for n in [2, 3] {
        let _ = fs::remove_file(&p.port);
        plug_in(&p.modem, &p.port);
        let end = Instant::now() + Duration::from_secs(5);
        while off(&p) < n {
            assert!(Instant::now() < end, "not off the {n}. time");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = fs::remove_file(&p.port);
    plug_in(&p.modem, &p.port);
    p.wait("modem=ready battery_mv=3400");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(off(&p), 3);
    // charged, and empty once more
    p.modem().battery = 3600;
    p.wait("battery_mv=3600 modem=ready");
}

#[test]
fn modem_without_battery() {
    let mut p = Phone::new("no-battery");
    p.start();
    p.wait("modem=ready battery_mv=0");
    assert!(!p.modem().log.contains(&"AT+CPOF".to_string()));
}

#[test]
fn finds_what_was_not_announced() {
    let mut p = Phone::new("look");
    p.modem().battery = 3450; // asked for often
    p.start_with("FBSHELL_MESSAGES_LOOK_MS=1000");
    p.wait("modem=ready");
    p.modem().store(0, &received("15555", "quiet", 1, 0)[0]);
    p.wait("unread=1 used=1");
    assert!(p.modem().log.iter().filter(|c| *c == "AT+CBC").count() > 3);
}

#[test]
fn switched_off_by_hand() {
    let mut p = Phone::new("off");
    p.start();
    p.modem().store(0, &received("15555", "just now", 1, 0)[0]);
    p.modem().say.push("\r\n+CMTI: \"ME\",1\r\n".into());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(p.ask("off"), "ok");
    p.wait("modem=off unread=1 restarted=0");
    assert!(p.ask("off").starts_with("error"));
    assert!(p.ask("send\t15555\tx").starts_with("error"));
    // on again at once: nobody did that, its board did
    let _ = fs::remove_file(&p.port);
    plug_in(&p.modem, &p.port);
    p.wait("modem=ready restarted=1");
    // it loses its power, and gets it back later
    fs::remove_file(&p.port).unwrap();
    p.modem().quit = true;
    p.wait("modem=none restarted=0");
    plug_in(&p.modem, &p.port);
    p.wait("modem=ready restarted=0");
}

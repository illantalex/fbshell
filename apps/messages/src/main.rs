//! SMS through a cellular modem with AT commands (an LTE module on USB): conversations, new
//! messages, names. `fbshell-messages service` runs in the background and does the work (see
//! service.rs), so messages come while the app is closed.
//!
//! /etc/fbshell/messages.conf (optional): `port = /dev/ttyUSB1`, if the modem is not found;
//! `switch_off = 3.4`, the voltage of the modem's battery below which it is switched off (0: never).

mod pdu;
mod port;
mod service;
mod store;
mod text;

use fbshell_sdk::ui::{fit, App, Color, Event, Flow, Frame, Key, Rect, TouchKind, Waker};
use service::{ask, watch, Paths};
use std::fs;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use store::{person, Message, State, Store};
use text::{plain, when, wrap};

const IN: Color = 0x2b3444;
const OUT: Color = 0x234a78;
/// Rows of a conversation on the display
const ROWS: usize = 16;
/// Columns of a message's text
const WIDTH: usize = 34;

const IS_OFF: &str = "It is off. Its power can be cut now; its own switch brings it back.";
/// Some boards switch the module on whenever it has power
const STARTED_AGAIN: &str = "The modem started again. Use the switch on its board.";

/// What the service's status file says
#[derive(Default)]
struct Modem {
    state: String,
    used: usize,
    total: usize,
    copied: usize,
    /// of its own battery, 0 if not known
    millivolts: u32,
    /// it started again by itself after "Switch off"
    restarted: bool,
}

impl Modem {
    fn read(path: &Path) -> Modem {
        let text = fs::read_to_string(path).unwrap_or_default();
        let get = |name: &str| text.lines().filter_map(|l| l.split_once('=')).find(|(n, _)| *n == name).map_or("", |x| x.1);
        let n = |name| get(name).parse().unwrap_or(0);
        // the file of a service that was killed is still there
        let runs = get("pid").parse().is_ok_and(|p: i32| p > 0 && unsafe { libc::kill(p, 0) } == 0);
        Modem { state: if runs { get("modem").into() } else { String::new() }, used: n("used"), total: n("total"), copied: n("copied"), millivolts: n("battery_mv") as u32, restarted: n("restarted") == 1 }
    }

    fn full(&self) -> bool {
        self.total > 0 && self.used >= self.total
    }

    fn says(&self) -> &'static str {
        match self.state.as_str() {
            "ready" => "Ready",
            "sim" => "The SIM is not ready",
            "silent" => "The modem does not answer",
            "none" => "No modem",
            "low" => "Modem off: its battery is empty",
            "off" => "The modem is switched off",
            _ => "The message service is not running",
        }
    }
}

struct Conversation {
    number: String,
    title: String,
    messages: Vec<Message>,
}

/// Newest first
fn conversations(store: &Store) -> Vec<Conversation> {
    let mut v: Vec<Conversation> = Vec::new();
    for m in store.messages() {
        match v.iter_mut().find(|c| person(&c.number) == person(&m.number)) {
            // the longer number is the one with the country's code
            Some(c) => {
                if m.number.len() > c.number.len() {
                    c.number = m.number.clone();
                }
                c.messages.push(m);
            }
            None => v.push(Conversation { number: m.number.clone(), title: String::new(), messages: vec![m] }),
        }
    }
    for c in &mut v {
        c.title = plain(store.name(&c.number).unwrap_or(&c.number));
    }
    v.sort_by_key(|c| std::cmp::Reverse(c.messages.last().map(|m| m.time)));
    v
}

fn items(list: &[Conversation]) -> Vec<(String, String)> {
    list.iter()
        .map(|c| {
            let last = c.messages.last().unwrap();
            let unread = c.messages.iter().filter(|m| m.state == State::New).count();
            let title = if unread > 0 { format!("({unread}) {}", c.title) } else { c.title.clone() };
            let time = when(last.time);
            let room = 37usize.saturating_sub(time.chars().count());
            let you = if last.out { "> " } else { "" };
            let text = fit(&format!("{you}{}", plain(&last.text).replace('\n', " ")), room);
            (title, format!("{time} {text}"))
        })
        .collect()
}

/// A row of a conversation: its text, and whether it is the line with the time
struct Row {
    out: bool,
    head: bool,
    bad: bool,
    text: String,
}

fn rows(messages: &[Message]) -> Vec<Row> {
    let mut v = Vec::new();
    for m in messages {
        let (note, bad) = match m.state {
            State::Sending => ("  sending", false),
            State::Failed => ("  NOT SENT", true),
            State::Unknown => ("  perhaps not sent", true),
            _ if m.missing > 0 => ("  a part is missing", true),
            _ => ("", false),
        };
        v.push(Row { out: m.out, head: true, bad, text: format!("{}{note}", when(m.time)) });
        v.extend(wrap(&plain(&m.text), WIDTH).into_iter().map(|text| Row { out: m.out, head: false, bad: false, text }));
    }
    v
}

/// What an answer of the service is for
#[derive(Clone, Copy, PartialEq)]
enum For {
    Send,
    Free,
    Off,
    Other,
}

/// The service can take a while (the network, a full memory): it is asked by a thread
struct Requests {
    to: Sender<(For, Vec<String>)>,
    answers: Receiver<(For, Result<String, String>)>,
}

impl Requests {
    fn start(paths: &Paths, waker: Waker) -> Requests {
        let (to, requests) = channel::<(For, Vec<String>)>();
        let (done, answers) = channel();
        let socket = paths.socket.clone();
        thread::spawn(move || {
            for (what, r) in requests {
                let r: Vec<&str> = r.iter().map(String::as_str).collect();
                let _ = done.send((what, ask(&socket, &r)));
                waker.wake();
            }
        });
        Requests { to, answers }
    }

    fn ask(&self, what: For, request: &[&str]) {
        let _ = self.to.send((what, request.iter().map(|s| s.to_string()).collect()));
    }
}

/// Wakes the app when the service has written something
fn watch_files(paths: &Paths, waker: Waker) {
    for folder in [paths.store.parent(), paths.status.parent()].into_iter().flatten() {
        let (fd, waker, folder) = (watch(folder, libc::IN_MODIFY | libc::IN_MOVED_TO), waker.clone(), folder.to_path_buf());
        // /run is busy: only the service's own files count
        let wanted = [paths.store.file_name(), paths.status.file_name()].map(|n| n.unwrap().to_os_string().into_encoded_bytes());
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                if fd < 0 || unsafe { libc::poll(&mut p, 1, -1) } < 0 {
                    eprintln!("cannot watch {}", folder.display());
                    return;
                }
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }.max(0) as usize;
                let names = text::watched(&buf[..n]);
                if names.iter().any(|n| wanted.iter().any(|w| w == n)) {
                    waker.wake();
                }
            }
        });
    }
}

enum Page {
    List,
    /// by number; the rows scrolled up from the end
    Chat { number: String, up: usize, text: String },
    New { number: String, text: String },
    Name { number: String, name: String },
    /// which message to delete
    Choose { number: String, sel: usize, top: usize },
    /// these, or the whole conversation
    Delete { number: String, ids: Vec<u32>, text: String },
    Modem,
    Free,
    Off,
}

fn size_note(text: &str) -> String {
    let (n, left) = pdu::size(text);
    match n {
        1 => format!("{left} characters left"),
        n => format!("{n} messages, {left} left in the last"),
    }
}

fn open_chat(number: &str) -> Page {
    Page::Chat { number: number.into(), up: 0, text: String::new() }
}

fn run_app() -> std::io::Result<()> {
    let paths = Paths::new();
    let mut app = App::new()?;
    let waker = app.waker()?;
    watch_files(&paths, waker.clone());
    let requests = Requests::start(&paths, waker);

    let load = || {
        let store = Store::load(&paths.store);
        let list = conversations(&store);
        let items = items(&list);
        (store, list, items, Modem::read(&paths.status))
    };
    let (mut store, mut list, mut shown, mut modem) = load();
    let (mut sel, mut top) = (0, 0);
    let mut page = Page::List;
    let mut note = String::new();
    let mut busy: Option<For> = None;

    app.run(|f: &mut Frame| {
        let t = f.theme();
        let input = matches!(f.event, Event::Key(_) | Event::Touch(..) | Event::None);
        let mut next: Option<Page> = None;
        while let Ok((what, answer)) = requests.answers.try_recv() {
            if what != For::Other {
                busy = None;
            }
            match (what, answer) {
                (For::Send, Ok(_)) => {
                    note = "Sent".into();
                    match &mut page {
                        // what was sent is in the conversation now
                        Page::New { number, .. } => next = Some(open_chat(number)),
                        Page::Chat { text, up, .. } => {
                            text.clear();
                            *up = 0;
                        }
                        _ => {}
                    }
                }
                (For::Off, Ok(_)) => note = IS_OFF.into(),
                (For::Free, Ok(n)) => note = format!("{n} messages deleted in the modem"),
                (For::Other, Ok(_)) => {}
                (_, Err(e)) => note = e,
            }
        }
        if f.event == Event::Tick {
            let chosen = list.get(sel).map(|c| c.number.clone());
            (store, list, shown, modem) = load();
            // the same conversation stays selected when another one moves up
            sel = chosen.and_then(|n| list.iter().position(|c| person(&c.number) == person(&n))).unwrap_or(0);
        }
        let find = |number: &str| list.iter().find(|c| person(&c.number) == person(number));

        match &mut page {
            Page::List => {
                f.header("Messages");
                let b = Rect::new(1, 20, 38, 3).columns(2, 2);
                if list.is_empty() {
                    f.label(2, 4, "No messages yet", t.fg);
                } else {
                    f.jump(&shown, &mut sel);
                    if let Some(i) = f.list(Rect::new(0, 1, 40, 18), &shown, &mut sel, &mut top) {
                        next = Some(open_chat(&list[i].number));
                    }
                }
                if f.button(b[0], "New message") {
                    next = Some(Page::New { number: String::new(), text: String::new() });
                }
                if f.button(b[1], "Modem") {
                    next = Some(Page::Modem);
                }
                if modem.full() {
                    f.label(1, 19, "Modem's memory full: none can arrive!", t.bad);
                } else if modem.state != "ready" {
                    f.label(1, 19, modem.says(), t.dim);
                } else {
                    f.label(1, 19, &fit(&note, 38), t.dim);
                }
            }
            Page::Chat { number, up, text } => {
                let Some(c) = find(number) else {
                    page = Page::List;
                    f.request_frame();
                    return Flow::Continue;
                };
                // read once somebody does something here, not when one comes to a dark display
                let new: Vec<String> = c.messages.iter().filter(|m| m.state == State::New).flat_map(|m| &m.ids).map(u32::to_string).collect();
                if input && !new.is_empty() {
                    requests.ask(For::Other, &["read", &new.join(",")]);
                }
                f.header_with(&c.title, "Back");
                let rows = rows(&c.messages);
                let most = rows.len().saturating_sub(ROWS);
                match f.event {
                    Event::Key(Key::Up) => *up += ROWS / 3,
                    Event::Key(Key::Down) => *up = up.saturating_sub(ROWS / 3),
                    Event::Touch(TouchKind::Down, _, y) if (1..=ROWS as u16).contains(&y) => {
                        // the upper half goes back, the lower one forward
                        *up = if y <= ROWS as u16 / 2 { *up + ROWS / 2 } else { up.saturating_sub(ROWS / 2) };
                    }
                    _ => {}
                }
                if matches!(f.event, Event::Key(Key::Up | Key::Down)) {
                    f.event = Event::None;
                }
                *up = (*up).min(most);
                let first = most - *up;
                for (i, r) in rows.iter().skip(first).take(ROWS).enumerate() {
                    let (x, bg) = if r.out { (40 - WIDTH as u16 - 2, OUT) } else { (0, IN) };
                    let y = 1 + i as u16;
                    f.fill(Rect::new(x, y, WIDTH as u16 + 2, 1), bg);
                    let color = if r.bad { t.bad } else if r.head { 0x98a4b8 } else { t.fg };
                    f.label(x + 1, y, &r.text, color);
                }
                let sends = busy == Some(For::Send);
                let before = text.len();
                let typed = f.input(Rect::new(0, 17, 40, 2), text, false);
                if text.len() != before && !sends {
                    note.clear();
                }
                let line = if note.is_empty() { size_note(text) } else { note.clone() };
                f.label(1, 19, &fit(&line, 38), t.dim);
                let b = Rect::new(1, 20, 38, 3).columns(3, 1);
                if (f.button(b[0], if sends { "Sending..." } else { "Send" }) || typed) && !sends && !text.trim().is_empty() {
                    requests.ask(For::Send, &["send", &c.number, text]);
                    busy = Some(For::Send);
                    note = "Sending".into();
                }
                if f.button(b[1], "Name") {
                    next = Some(Page::Name { number: c.number.clone(), name: store.name(&c.number).unwrap_or("").into() });
                }
                if f.button(b[2], "Delete") {
                    next = Some(Page::Choose { number: c.number.clone(), sel: c.messages.len(), top: 0 });
                }
                if f.back() {
                    next = Some(Page::List);
                }
            }
            Page::New { number, text } => {
                f.header_with("New message", "Back");
                let sends = busy == Some(For::Send);
                f.label(1, 2, "To", t.dim);
                let before = (number.len(), text.len());
                let to = f.input(Rect::new(1, 3, 38, 2), number, false);
                f.label(1, 6, "Text", t.dim);
                let typed = f.input(Rect::new(1, 7, 38, 2), text, false);
                if before != (number.len(), text.len()) && !sends {
                    note.clear();
                }
                f.label(1, 9, &size_note(text), t.dim);
                for (i, l) in wrap(&plain(text), 36).iter().rev().take(5).rev().enumerate() {
                    f.label(2, 11 + i as u16, l, t.fg);
                }
                f.label(1, 18, &fit(&note, 38), if sends { t.dim } else { t.bad });
                let send = f.button(Rect::new(1, 20, 38, 3), if sends { "Sending..." } else { "Send" });
                if to {
                    f.set_focus(1);
                }
                if (send || typed) && !sends {
                    match pdu::number(number) {
                        None => {
                            note = "To: a number, such as +491234567".into();
                            f.set_focus(0);
                            f.request_frame();
                        }
                        Some(_) if text.trim().is_empty() => {
                            note = "There is no text".into();
                            f.set_focus(1);
                            f.request_frame();
                        }
                        Some(n) => {
                            *number = n;
                            requests.ask(For::Send, &["send", number, text]);
                            busy = Some(For::Send);
                            note = "Sending".into();
                        }
                    }
                }
                if f.back() {
                    next = Some(Page::List);
                }
            }
            Page::Name { number, name } => {
                f.header_with("Name", "Back");
                f.label(2, 3, number, t.dim);
                let entered = f.input(Rect::new(2, 5, 36, 2), name, false);
                let b = Rect::new(2, 9, 36, 3).columns(2, 2);
                if f.button(b[0], "Save") || entered {
                    requests.ask(For::Other, &["name", number, name]);
                    next = Some(open_chat(number));
                }
                if f.button(b[1], "Cancel") || f.back() {
                    next = Some(open_chat(number));
                }
            }
            Page::Choose { number, sel, top } => {
                let Some(c) = find(number) else {
                    page = Page::List;
                    f.request_frame();
                    return Flow::Continue;
                };
                f.header_with("Delete which one?", "Back");
                let mut v: Vec<(String, String)> = vec![("The whole conversation".into(), format!("{} messages", c.messages.len()))];
                v.extend(c.messages.iter().map(|m| {
                    (plain(&m.text).replace('\n', " "), format!("{}{}", when(m.time), if m.out { "  from you" } else { "" }))
                }));
                if let Some(i) = f.list(Rect::new(0, 1, 40, 22), &v, sel, top) {
                    let (ids, text) = match i {
                        0 => (c.messages.iter().flat_map(|m| m.ids.clone()).collect(), format!("All {} messages", c.messages.len())),
                        i => (c.messages[i - 1].ids.clone(), v[i].0.clone()),
                    };
                    next = Some(Page::Delete { number: number.clone(), ids, text });
                }
                if f.back() {
                    next = Some(open_chat(number));
                }
            }
            Page::Delete { number, ids, text } => {
                f.header_with("Delete", "Back");
                f.label(2, 3, "Delete this, here and in the modem?", t.fg);
                for (i, l) in wrap(text, 36).iter().take(5).enumerate() {
                    f.label(2, 5 + i as u16, l, t.accent);
                }
                let b = Rect::new(2, 12, 36, 3).columns(2, 2);
                if f.button(b[0], "Keep") || f.back() {
                    next = Some(open_chat(number));
                }
                if f.button(b[1], "Delete") {
                    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
                    requests.ask(For::Other, &["delete", &ids.join(",")]);
                    next = Some(open_chat(number));
                }
            }
            Page::Modem => {
                f.header_with("Modem", "Back");
                f.label(2, 2, modem.says(), if modem.state == "ready" { t.good } else { t.bad });
                if modem.millivolts > 0 {
                    let low = modem.millivolts < 3550;
                    let text = format!("Its battery: {:.2} V{}", modem.millivolts as f32 / 1000.0, if low { ", charge it" } else { "" });
                    f.label(2, 3, &text, if low { t.bad } else { t.fg });
                }
                if modem.total > 0 {
                    f.label(2, 4, &format!("Its memory: {} of {} messages", modem.used, modem.total), if modem.full() { t.bad } else { t.fg });
                    f.label(2, 5, &format!("{} of them are on the phone", modem.copied), t.fg);
                }
                f.label(2, 6, &format!("On the phone: {}", list.iter().map(|c| c.messages.len()).sum::<usize>()), t.fg);
                let b = Rect::new(2, 8, 36, 3).columns(2, 2);
                let on = busy.is_none() && modem.state == "ready";
                if f.button(b[0], if busy == Some(For::Free) { "Deleting..." } else { "Free memory" }) && on && modem.used > 0 {
                    next = Some(Page::Free);
                }
                if f.button(b[1], if busy == Some(For::Off) { "Wait..." } else { "Switch off" }) && on {
                    next = Some(Page::Off);
                }
                let (keep, vibrate) = (store.option("keep-empty", false), store.option("vibrate", true));
                if f.toggle(Rect::new(2, 12, 36, 3), if keep { "New ones: only on the phone" } else { "New ones: also in the modem" }, keep) {
                    requests.ask(For::Other, &["option", "keep-empty", if keep { "0" } else { "1" }]);
                }
                if f.toggle(Rect::new(2, 16, 36, 3), if vibrate { "Vibrate: on" } else { "Vibrate: off" }, vibrate) {
                    requests.ask(For::Other, &["option", "vibrate", if vibrate { "0" } else { "1" }]);
                }
                let again = modem.restarted && (note.is_empty() || note == IS_OFF);
                let (text, color) = if again { (STARTED_AGAIN, t.bad) } else { (note.as_str(), t.fg) };
                for (i, l) in wrap(text, 36).iter().take(3).enumerate() {
                    f.label(2, 20 + i as u16, l, color);
                }
                if f.back() {
                    next = Some(Page::List);
                }
            }
            Page::Off => {
                f.header_with("Switch the modem off", "Back");
                let text = "Switch the modem off?\n\nNo messages and no mobile internet then, until you switch it on by hand. \
                            Do this before you cut its power, which could harm it while it runs.";
                for (i, l) in wrap(text, 36).iter().enumerate() {
                    f.label(2, 2 + i as u16, l, t.fg);
                }
                let b = Rect::new(2, 15, 36, 3).columns(2, 2);
                if f.button(b[0], "Leave it on") || f.back() {
                    next = Some(Page::Modem);
                }
                if f.button(b[1], "Switch off") {
                    requests.ask(For::Off, &["off"]);
                    busy = Some(For::Off);
                    next = Some(Page::Modem);
                }
            }
            Page::Free => {
                f.header_with("Free the modem's memory", "Back");
                let text = format!(
                    "Delete the messages in the modem that are on the phone?\n\nThat is {} of {}. They stay on the phone. \
                     If you put the SIM or the modem into another device, they are not there any more.",
                    modem.copied, modem.used
                );
                for (i, l) in wrap(&text, 36).iter().enumerate() {
                    f.label(2, 2 + i as u16, l, t.fg);
                }
                let b = Rect::new(2, 15, 36, 3).columns(2, 2);
                if f.button(b[0], "Keep") || f.back() {
                    next = Some(Page::Modem);
                }
                if f.button(b[1], "Delete") {
                    requests.ask(For::Free, &["free"]);
                    busy = Some(For::Free);
                    next = Some(Page::Modem);
                }
            }
        }
        if let Some(p) = next {
            if busy.is_none() && !matches!(page, Page::New { .. }) {
                note.clear();
            }
            page = p;
            f.set_focus(0);
            f.request_frame();
        }
        Flow::Continue
    })
}

fn main() -> std::io::Result<()> {
    match std::env::args().nth(1).as_deref() {
        None => run_app(),
        Some("service") => service::run(),
        Some("status") => {
            let p = Paths::new();
            print!("{}", fs::read_to_string(p.status)?);
            Ok(())
        }
        Some(_) => {
            eprintln!("usage: fbshell-messages [service | status]");
            std::process::exit(1);
        }
    }
}

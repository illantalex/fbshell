//! Telegram on the phone: the chats, reading and writing. `fbshell-telegram service` runs in the
//! background and does the work (see service.rs), so messages come while the app is closed.
//!
//! It talks to Telegram itself, as an app of its own: that needs an api_id and an api_hash from
//! my.telegram.org, which the app asks for before the login.

mod convert;
mod service;
mod session;
mod store;

use fbshell_sdk::service::{ask, wake_for};
use fbshell_sdk::text::{plain, unescape, when, wrap};
use fbshell_sdk::ui::{fit, App, Color, Event, Flow, Frame, Key, Rect, TouchKind, Waker};
use service::Paths;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use store::{read_chats, read_contacts, read_history, Chat, Kind, Msg, State};

const IN: Color = 0x2b3444;
const OUT: Color = 0x234a78;
/// Rows of a chat on the display, and where one can only read
const ROWS: usize = 16;
const ROWS_READ: usize = 18;
/// Columns of a message's text
const WIDTH: usize = 34;

/// What the service's status file says
#[derive(Default, PartialEq)]
struct Now {
    state: String,
    hint: String,
    who: String,
    vibrate: bool,
}

impl Now {
    fn read(path: &Path) -> Now {
        let text = fs::read_to_string(path).unwrap_or_default();
        let get = |name: &str| text.lines().filter_map(|l| l.split_once('=')).find(|(n, _)| *n == name).map_or("", |x| x.1);
        // the file of a service that was killed is still there
        let runs = get("pid").parse().is_ok_and(|p: i32| p > 0 && unsafe { libc::kill(p, 0) } == 0);
        Now {
            state: if runs { get("state").into() } else { String::new() },
            hint: unescape(get("hint")),
            who: unescape(get("who")),
            vibrate: get("vibrate") != "0",
        }
    }

    /// Before the chats
    fn login(&self) -> bool {
        matches!(self.state.as_str(), "" | "app" | "phone" | "code" | "password")
    }

    fn says(&self) -> String {
        match self.state.as_str() {
            "ready" => String::new(),
            "connecting" => "Connecting...".into(),
            "offline" => format!("Offline: {}", self.hint),
            _ => "The Telegram service is not running".into(),
        }
    }
}

fn items(list: &[Chat]) -> Vec<(String, String)> {
    list.iter()
        .map(|c| {
            let title = plain(&c.title).replace('\n', " ");
            let title = match c.unread {
                0 => title,
                // in the same form, but it did not vibrate
                n if c.muted => format!("[{n}] {title}"),
                n => format!("({n}) {title}"),
            };
            let time = when(c.time);
            let room = 37usize.saturating_sub(time.chars().count());
            let you = if c.out { "> " } else { "" };
            (title, format!("{time} {}", fit(&format!("{you}{}", plain(&c.text).replace('\n', " ")), room)))
        })
        .collect()
}

/// A row of a chat: its text, and whether it is the line with the time
struct Row {
    out: bool,
    head: bool,
    text: String,
}

/// The chat on the display
#[derive(Default)]
struct View {
    id: i64,
    loaded: bool,
    more: bool,
    rows: Vec<Row>,
    /// the newest message
    last: i32,
}

fn rows(msgs: &[(Msg, State)]) -> Vec<Row> {
    let mut v = Vec::new();
    for (m, state) in msgs {
        let from = plain(&m.from).replace('\n', " ");
        let note = match state {
            State::In if from.is_empty() => String::new(),
            State::In => format!("  {from}"),
            State::Sent => "  sent".into(),
            State::Read => "  read".into(),
        };
        v.push(Row { out: m.out, head: true, text: fit(&format!("{}{note}", when(m.time)), WIDTH) });
        v.extend(wrap(&plain(&m.text), WIDTH).into_iter().map(|text| Row { out: m.out, head: false, text }));
    }
    v
}

impl View {
    /// Again from the file; rows that were added at the end, for a place further up to stay
    fn load(&mut self, dir: &Path, id: i64) -> usize {
        if self.id != id {
            *self = View { id, ..View::default() };
        }
        let Some((msgs, more)) = read_history(dir, id) else {
            self.loaded = false;
            return 0;
        };
        let last = msgs.last().map_or(0, |m| m.0.id);
        let new = msgs.iter().position(|m| m.0.id > self.last).filter(|_| self.last > 0);
        let added = new.map_or(0, |i| rows(&msgs[i..]).len());
        *self = View { id, loaded: true, more, rows: rows(&msgs), last };
        added
    }
}

/// What an answer of the service is for
#[derive(Clone, Copy, PartialEq)]
enum For {
    Login,
    Load(i64),
    Send(i64),
    Other,
}

type Answer = (For, Result<String, String>);

/// The network takes its time: each request has a thread
struct Requests {
    socket: PathBuf,
    done: Sender<Answer>,
    answers: Receiver<Answer>,
    waker: Waker,
}

impl Requests {
    fn ask(&self, what: For, request: &[&str]) {
        let r: Vec<String> = request.iter().map(|s| s.to_string()).collect();
        let (socket, done, waker) = (self.socket.clone(), self.done.clone(), self.waker.clone());
        thread::spawn(move || {
            let r: Vec<&str> = r.iter().map(String::as_str).collect();
            let _ = done.send((what, ask(&socket, &r)));
            waker.wake();
        });
    }
}

enum Page {
    /// the login, or the chats
    Main,
    /// the rows scrolled up from the end
    Chat { id: i64, title: String, up: usize, text: String },
    Contacts { sel: usize, top: usize },
    Account,
    LogOut,
}

fn lines(f: &mut Frame, x: u16, y: u16, text: &str, width: usize, most: usize, color: Color) -> u16 {
    let l = wrap(&plain(text), width);
    let n = l.len().min(most);
    for (i, l) in l.iter().take(n).enumerate() {
        f.label(x, y + i as u16, l, color);
    }
    y + n as u16
}

/// The steps before the chats; the fields keep what was typed until the next step
fn login(f: &mut Frame, now: &Now, fields: &mut [String; 2], note: &str, busy: bool, requests: &Requests) -> bool {
    let t = f.theme();
    let (title, text) = match now.state.as_str() {
        "app" => ("Telegram", "Make an app at my.telegram.org, under \"API development tools\", and enter what it shows:"),
        "phone" => ("Log in", "Your number, with the country's code, such as +491234567:"),
        "code" => ("The code", now.hint.as_str()),
        "password" => ("The password", "Your account has a password. Checking it takes the phone up to a minute."),
        _ => {
            f.header("Telegram");
            f.label(2, 3, "The Telegram service is not running", t.bad);
            return false;
        }
    };
    f.header(title);
    let mut y = lines(f, 2, 2, text, 36, 6, t.fg) + 1;
    let mut entered = false;
    if now.state == "app" {
        f.label(2, y, "api_id", t.dim);
        let next = f.input(Rect::new(2, y + 1, 36, 2), &mut fields[0], false);
        f.label(2, y + 4, "api_hash", t.dim);
        entered = f.input(Rect::new(2, y + 5, 36, 2), &mut fields[1], false);
        if next {
            f.set_focus(1);
            f.request_frame();
        }
        y += 8;
    } else {
        if now.state == "password" && !now.hint.is_empty() {
            y = lines(f, 2, y, &now.hint, 36, 2, t.dim) + 1;
        }
        if matches!(f.event, Event::Key(Key::Char(_) | Key::Backspace)) {
            f.set_focus(0);
        }
        entered |= f.input(Rect::new(2, y, 36, 2), &mut fields[0], now.state == "password");
        y += 3;
    }
    lines(f, 2, y, note, 36, 3, if busy { t.dim } else { t.bad });
    let b = Rect::new(2, 19, 36, 3).columns(2, 2);
    let (go, back) = match now.state.as_str() {
        "app" => ("Next", ""),
        "phone" => ("Next", "Other api_id"),
        _ => ("Log in", "Other number"),
    };
    let pressed = f.button(if back.is_empty() { Rect::new(2, 19, 36, 3) } else { b[0] }, if busy { "Wait..." } else { go });
    if !back.is_empty() && f.button(b[1], back) && !busy {
        requests.ask(For::Other, &["back"]);
    }
    if (pressed || entered) && !busy && !fields[0].trim().is_empty() {
        match now.state.as_str() {
            "app" => requests.ask(For::Login, &["app", &fields[0], &fields[1]]),
            what => requests.ask(For::Login, &[what, &fields[0]]),
        }
        return true;
    }
    false
}

fn run_app() -> std::io::Result<()> {
    let paths = Paths::new();
    let mut app = App::new()?;
    let waker = app.waker()?;
    let (done, answers) = channel();
    let requests = Requests { socket: paths.socket.clone(), done, answers, waker: waker.clone() };
    if let (Some(folder), Some(name)) = (paths.status.parent(), paths.status.file_name()) {
        let name = name.as_encoded_bytes().to_vec();
        wake_for(folder, move |n| n == name, waker.clone());
    }
    wake_for(&paths.chats, |n| !n.starts_with(b"."), waker);

    let mut now = Now::read(&paths.status);
    let mut list = read_chats(&paths.chats);
    let mut shown = items(&list);
    let mut contacts: Vec<(i64, String)> = Vec::new();
    let mut view = View::default();
    let mut drafts: HashMap<i64, String> = HashMap::new();
    let mut fields = [String::new(), String::new()];
    let (mut sel, mut top) = (0, 0);
    let mut page = Page::Main;
    let mut note = String::new();
    let mut busy: Option<For> = None;
    // the newest message that was reported as read, and the chat that was asked for
    let (mut read, mut loading) = ((0, 0), None);
    // the chat on the display was asked for since the connection is there
    let mut asked = false;
    requests.ask(For::Other, &["wake"]);

    app.run(|f: &mut Frame| {
        let t = f.theme();
        let input = matches!(f.event, Event::Key(_) | Event::Touch(..) | Event::None);
        let mut next: Option<Page> = None;
        while let Ok((what, answer)) = requests.answers.try_recv() {
            if busy == Some(what) {
                busy = None;
            }
            if let For::Load(id) = what {
                if loading == Some(id) {
                    loading = None;
                }
                if view.id == id {
                    view.load(&paths.chats, id);
                }
            }
            match (what, answer) {
                (For::Send(id), Ok(_)) => {
                    note.clear();
                    match &mut page {
                        Page::Chat { id: open, text, up, .. } if *open == id => {
                            text.clear();
                            *up = 0;
                        }
                        _ => drop(drafts.remove(&id)),
                    }
                }
                (For::Login, Ok(_)) => note.clear(),
                (_, Ok(_)) => {}
                (_, Err(e)) => note = e,
            }
        }
        if f.event == Event::Tick {
            let before = std::mem::replace(&mut now, Now::read(&paths.status));
            if before.state != now.state {
                asked = false;
                // not for the next one to read, and the next step starts empty
                fields = [String::new(), String::new()];
                if now.login() {
                    note.clear();
                    next = Some(Page::Main);
                }
            }
            let chosen = list.get(sel).map(|c| c.id);
            list = read_chats(&paths.chats);
            shown = items(&list);
            // the same chat stays selected when another one moves up
            sel = chosen.and_then(|i| list.iter().position(|c| c.id == i)).unwrap_or(0);
            if let Page::Chat { id, up, .. } = &mut page {
                let added = view.load(&paths.chats, *id);
                if *up > 0 {
                    *up += added;
                }
            }
        }

        match &mut page {
            Page::Main if now.login() => {
                if login(f, &now, &mut fields, &note, busy == Some(For::Login), &requests) {
                    busy = Some(For::Login);
                    note = "Please wait".into();
                }
            }
            Page::Main => {
                f.header("Telegram");
                if list.is_empty() {
                    f.label(2, 4, if now.state == "ready" { "No chats yet" } else { "The chats are not loaded yet" }, t.fg);
                } else {
                    f.jump(&shown, &mut sel);
                    if let Some(i) = f.list(Rect::new(0, 1, 40, 18), &shown, &mut sel, &mut top) {
                        next = Some(Page::Chat { id: list[i].id, title: list[i].title.clone(), up: 0, text: String::new() });
                    }
                }
                let line = if now.state == "ready" { note.clone() } else { now.says() };
                f.label(1, 19, &fit(&line, 38), t.dim);
                let b = Rect::new(1, 20, 38, 3).columns(2, 2);
                if f.button(b[0], "Contacts") {
                    contacts = read_contacts(&paths.chats);
                    next = Some(Page::Contacts { sel: 0, top: 0 });
                }
                if f.button(b[1], "Account") {
                    next = Some(Page::Account);
                }
            }
            Page::Chat { id, title, up, text } => {
                let chat = list.iter().find(|c| c.id == *id);
                let write = chat.is_none_or(|c| c.write);
                let rows = if write { ROWS } else { ROWS_READ };
                f.header_with(&plain(title), "Back");
                // read once somebody does something here, not when one comes to a dark display
                if input && *up == 0 && view.loaded && chat.is_some_and(|c| c.unread > 0) && read != (*id, view.last) && now.state == "ready" {
                    read = (*id, view.last);
                    requests.ask(For::Other, &["read", &id.to_string()]);
                }
                // again after a long time without a connection
                if !view.loaded && !asked && loading.is_none() && now.state == "ready" {
                    asked = true;
                    loading = Some(*id);
                    requests.ask(For::Load(*id), &["open", &id.to_string()]);
                }
                let most = view.rows.len().saturating_sub(rows);
                let mut older = false;
                match f.event {
                    Event::Key(Key::Up) => {
                        older = *up >= most;
                        *up += rows / 3;
                    }
                    Event::Key(Key::Down) => *up = up.saturating_sub(rows / 3),
                    Event::Touch(TouchKind::Down, _, y) if (1..=rows as u16).contains(&y) => {
                        // the upper half goes back, the lower one forward
                        if y <= rows as u16 / 2 {
                            older = *up >= most;
                            *up += rows / 2;
                        } else {
                            *up = up.saturating_sub(rows / 2);
                        }
                    }
                    _ => {}
                }
                if matches!(f.event, Event::Key(Key::Up | Key::Down)) {
                    f.event = Event::None;
                }
                *up = (*up).min(most);
                if older && view.more && view.loaded && loading.is_none() {
                    loading = Some(*id);
                    requests.ask(For::Load(*id), &["older", &id.to_string()]);
                }
                let first = most - *up;
                for (i, r) in view.rows.iter().skip(first).take(rows).enumerate() {
                    let (x, bg) = if r.out { (40 - WIDTH as u16 - 2, OUT) } else { (0, IN) };
                    let y = 1 + i as u16;
                    f.fill(Rect::new(x, y, WIDTH as u16 + 2, 1), bg);
                    f.label(x + 1, y, &r.text, if r.head { 0x98a4b8 } else { t.fg });
                }
                if view.rows.is_empty() {
                    f.label(2, 4, if view.loaded {
                        "No messages yet"
                    } else if loading.is_some() {
                        "Loading..."
                    } else {
                        "The messages are not loaded"
                    }, t.dim);
                }
                let sends = busy == Some(For::Send(*id));
                let mut typed = false;
                if write {
                    // the first thing here that can have the focus: a letter is for the text
                    if matches!(f.event, Event::Key(Key::Char(_) | Key::Backspace)) {
                        f.set_focus(0);
                    }
                    let before = text.len();
                    typed = f.input(Rect::new(0, 17, 40, 2), text, false);
                    if text.len() != before && !sends {
                        note.clear();
                    }
                }
                let line = match () {
                    _ if now.state != "ready" => now.says(),
                    _ if !note.is_empty() => note.clone(),
                    _ if loading == Some(*id) && view.loaded => "Loading...".into(),
                    _ if *up >= most && view.more && view.loaded => "Once more up: older messages".into(),
                    _ if !write && chat.is_some_and(|c| c.kind == Kind::Channel) => "A channel: only to read".into(),
                    _ if !write => "You cannot write here".into(),
                    _ => String::new(),
                };
                f.label(1, 19, &fit(&line, 38), t.dim);
                let b = Rect::new(1, 20, 38, 3).columns(2, 2);
                let end = if write {
                    if (f.button(b[0], if sends { "Sending..." } else { "Send" }) || typed) && busy.is_none() && !text.trim().is_empty() {
                        requests.ask(For::Send(*id), &["send", &id.to_string(), text]);
                        busy = Some(For::Send(*id));
                        note = "Sending".into();
                    }
                    b[1]
                } else {
                    Rect::new(1, 20, 38, 3)
                };
                if f.button(end, "To the end") {
                    *up = 0;
                    f.request_frame();
                }
                if f.back() {
                    next = Some(Page::Main);
                }
            }
            Page::Contacts { sel, top } => {
                f.header_with("Contacts", "Back");
                if contacts.is_empty() {
                    f.label(2, 4, "No contacts on Telegram", t.fg);
                } else {
                    let names: Vec<(String, String)> = contacts.iter().map(|c| (plain(&c.1), String::new())).collect();
                    f.jump(&names, sel);
                    if let Some(i) = f.list(Rect::new(0, 1, 40, 22), &names, sel, top) {
                        next = Some(Page::Chat { id: contacts[i].0, title: contacts[i].1.clone(), up: 0, text: String::new() });
                    }
                }
                if f.back() {
                    next = Some(Page::Main);
                }
            }
            Page::Account => {
                f.header_with("Account", "Back");
                f.label(2, 2, &fit(&plain(&now.who), 36), t.fg);
                let (line, color) = if now.state == "ready" { ("Connected".into(), t.good) } else { (now.says(), t.bad) };
                lines(f, 2, 3, &line, 36, 2, color);
                if f.toggle(Rect::new(2, 6, 36, 3), if now.vibrate { "Vibrate: on" } else { "Vibrate: off" }, now.vibrate) {
                    requests.ask(For::Other, &["vibrate", if now.vibrate { "0" } else { "1" }]);
                }
                if f.button(Rect::new(2, 10, 36, 3), "Log out") {
                    next = Some(Page::LogOut);
                }
                lines(f, 2, 15, &note, 36, 3, t.bad);
                if f.back() {
                    next = Some(Page::Main);
                }
            }
            Page::LogOut => {
                f.header_with("Log out", "Back");
                let text = "Log out of Telegram on this phone?\n\nThe messages stay with Telegram. For the next login it sends a new code.";
                lines(f, 2, 2, text, 36, 10, t.fg);
                let b = Rect::new(2, 15, 36, 3).columns(2, 2);
                if f.button(b[0], "Stay") || f.back() {
                    next = Some(Page::Account);
                }
                if f.button(b[1], "Log out") {
                    requests.ask(For::Other, &["logout"]);
                    next = Some(Page::Account);
                }
            }
        }
        if let Some(mut p) = next {
            if let Page::Chat { id, text, .. } = &mut page {
                // what was typed waits for the next time
                let text = std::mem::take(text);
                if text.is_empty() {
                    drafts.remove(id);
                } else {
                    drafts.insert(*id, text);
                }
            }
            if let Page::Chat { id, text, .. } = &mut p {
                *text = drafts.get(id).cloned().unwrap_or_default();
                view.load(&paths.chats, *id);
                asked = now.state == "ready";
                if asked {
                    loading = Some(*id);
                    requests.ask(For::Load(*id), &["open", &id.to_string()]);
                }
            }
            if busy.is_none() {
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
            print!("{}", fs::read_to_string(Paths::new().status)?);
            Ok(())
        }
        Some(_) => {
            eprintln!("fbshell-telegram [service | status]");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::tests::folder;
    use store::Model;

    #[test]
    fn view_keeps_its_place() {
        let dir = folder("view");
        let msg = |id: i32, text: &str| Msg { id, out: false, time: 0, from: "Ann".into(), text: text.into() };
        let mut m = Model::new(&dir);
        m.history(5, vec![msg(2, "two"), msg(3, "three\nlines\nhere")], false, true);
        m.save().unwrap();
        let mut v = View::default();
        assert_eq!(v.load(&dir, 5), 0);
        assert!(v.loaded && v.more);
        assert_eq!((v.rows.len(), v.last), (6, 3));
        // older ones come in front, that moves nothing
        m.history(5, vec![msg(1, "one")], true, false);
        m.save().unwrap();
        assert_eq!((v.load(&dir, 5), v.rows.len(), v.more), (0, 8, false));
        m.history(5, vec![msg(3, "three"), msg(4, "four")], false, false);
        m.save().unwrap();
        assert_eq!(v.load(&dir, 5), 2);
        // another chat starts anew
        assert_eq!(v.load(&dir, 6), 0);
        assert!(!v.loaded && v.rows.is_empty());
    }

    #[test]
    fn heads_fit() {
        let m = Msg { id: 1, out: false, time: 0, from: "A very long name of somebody in a group".into(), text: String::new() };
        assert!(rows(&[(m, State::In)])[0].text.chars().count() <= WIDTH);
    }
}

//! What the service knows of the chats, and the files by which the app sees it. They are in /run,
//! so in memory: Telegram keeps the messages, and nothing of them stays on the phone's card.
//!
//! In the folder, with fields separated by tabs:
//!   chats      id kind unread muted write pinned time out title text
//!   contacts   id name
//!   m<id>      "H" more; then id out time state from text, oldest first

use fbshell_sdk::text::{escape, unescape};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Chats whose messages are kept
const OPEN: usize = 8;
/// Messages kept of a chat that is not being read
const KEEP: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    User,
    Group,
    Channel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chat {
    /// as in Telegram's bot API: users positive, groups and channels negative
    pub id: i64,
    pub kind: Kind,
    pub title: String,
    pub unread: i32,
    pub muted: bool,
    /// whether one may write there
    pub write: bool,
    pub pinned: bool,
    pub time: i64,
    pub out: bool,
    /// of the last message
    pub text: String,
    /// the last message's number
    pub last: i32,
    /// up to this one the other side has read
    pub read_out: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    In,
    Sent,
    Read,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub id: i32,
    pub out: bool,
    pub time: i64,
    /// who wrote it, in a group
    pub from: String,
    pub text: String,
}

#[derive(Default)]
pub struct History {
    pub msgs: Vec<Msg>,
    /// there are older ones
    pub more: bool,
    used: u64,
}

/// What a new message means for the phone
#[derive(Debug, PartialEq)]
pub enum New {
    /// the chat is not in the list
    Unknown,
    /// seen already, one's own, or of a muted chat
    Quiet,
    Notify,
}

#[derive(Default)]
pub struct Model {
    dir: PathBuf,
    pub chats: Vec<Chat>,
    pub histories: HashMap<i64, History>,
    clock: u64,
    written: HashMap<String, String>,
}

fn flag(b: bool) -> u8 {
    b as u8
}

fn kind(k: Kind) -> &'static str {
    match k {
        Kind::User => "user",
        Kind::Group => "group",
        Kind::Channel => "channel",
    }
}

pub fn file_of(id: i64) -> String {
    format!("m{id}")
}

impl Model {
    pub fn new(dir: &Path) -> Model {
        Model { dir: dir.into(), ..Model::default() }
    }

    pub fn chat(&mut self, id: i64) -> Option<&mut Chat> {
        self.chats.iter_mut().find(|c| c.id == id)
    }

    /// Of chats that are not muted
    pub fn unread(&self) -> i32 {
        self.chats.iter().filter(|c| !c.muted).map(|c| c.unread).sum()
    }

    pub fn put(&mut self, chat: Chat) {
        match self.chat(chat.id) {
            Some(c) => *c = chat,
            None => self.chats.push(chat),
        }
    }

    /// A message that was written just now, here or elsewhere
    pub fn arrived(&mut self, chat: i64, m: Msg, silent: bool) -> New {
        let known = self.chat(chat).is_some();
        if let Some(h) = self.histories.get_mut(&chat) {
            insert(&mut h.msgs, m.clone());
        }
        if !known {
            return New::Unknown;
        }
        let c = self.chat(chat).unwrap();
        if m.id <= c.last {
            return New::Quiet;
        }
        (c.last, c.time, c.out, c.text) = (m.id, m.time, m.out, m.text);
        if m.out {
            return New::Quiet;
        }
        c.unread += 1;
        if c.muted || silent {
            New::Quiet
        } else {
            New::Notify
        }
    }

    pub fn edited(&mut self, chat: i64, m: Msg) {
        if let Some(c) = self.chat(chat).filter(|c| c.last == m.id) {
            c.text = m.text.clone();
        }
        if let Some(old) = self.histories.get_mut(&chat).and_then(|h| h.msgs.iter_mut().find(|o| o.id == m.id)) {
            *old = m;
        }
    }

    /// Channels number their messages themselves, all other chats share their numbers, and
    /// Telegram does not say which chat it was
    pub fn deleted(&mut self, channel: Option<i64>, ids: &[i32]) {
        // a supergroup or channel: -100...
        let concerned = |id: i64| channel.map_or(id > -1_000_000_000_000, |c| c == id);
        for (_, h) in self.histories.iter_mut().filter(|(id, _)| concerned(**id)) {
            h.msgs.retain(|m| !ids.contains(&m.id));
        }
        for c in self.chats.iter_mut().filter(|c| concerned(c.id) && ids.contains(&c.last)) {
            match self.histories.get(&c.id).and_then(|h| h.msgs.last()) {
                // `last` stays: nothing older is new
                Some(m) => (c.time, c.out, c.text) = (m.time, m.out, m.text.clone()),
                None => c.text = "(deleted)".into(),
            }
        }
    }

    /// Read on another device, or here
    pub fn read(&mut self, chat: i64, still_unread: i32) {
        if let Some(c) = self.chat(chat) {
            c.unread = still_unread;
        }
    }

    pub fn read_by_them(&mut self, chat: i64, up_to: i32) {
        if let Some(c) = self.chat(chat) {
            c.read_out = c.read_out.max(up_to);
        }
    }

    /// Messages from Telegram's side: the newest ones (`older` false), or those before the first
    pub fn history(&mut self, chat: i64, mut msgs: Vec<Msg>, older: bool, more: bool) {
        self.clock += 1;
        let clock = self.clock;
        msgs.sort_by_key(|m| m.id);
        let h = self.histories.entry(chat).or_default();
        h.used = clock;
        if older {
            h.more = more;
        } else {
            // those before would have a gap in front of these, unless they meet
            let meets = msgs.first().is_some_and(|f| h.msgs.iter().any(|m| m.id == f.id));
            if meets {
                // what is no longer there was deleted
                let first = msgs[0].id;
                h.msgs.retain(|m| m.id < first);
            } else {
                h.msgs.clear();
                h.more = more;
            }
        }
        for m in msgs {
            insert(&mut h.msgs, m);
        }
        while self.histories.len() > OPEN {
            let oldest = self.histories.iter().min_by_key(|(_, h)| h.used).map(|(id, _)| *id).unwrap();
            self.histories.remove(&oldest);
            let name = file_of(oldest);
            let _ = fs::remove_file(self.dir.join(&name));
            self.written.remove(&name);
        }
    }

    /// Long offline, or another login: what is kept may have gaps
    pub fn forget(&mut self, all: bool) {
        for id in self.histories.drain().map(|(id, _)| id) {
            let _ = fs::remove_file(self.dir.join(file_of(id)));
            self.written.remove(&file_of(id));
        }
        if all {
            self.chats.clear();
            for name in ["chats", "contacts"] {
                let _ = fs::remove_file(self.dir.join(name));
                self.written.remove(name);
            }
        }
    }

    fn write(&mut self, name: &str, text: String) -> io::Result<()> {
        if self.written.get(name) != Some(&text) {
            replace(&self.dir.join(name), &text)?;
            self.written.insert(name.into(), text);
        }
        Ok(())
    }

    pub fn contacts(&mut self, mut list: Vec<(i64, String)>) -> io::Result<()> {
        list.sort_by_key(|c| c.1.to_lowercase());
        self.write("contacts", list.iter().map(|(id, name)| format!("{id}\t{}\n", escape(name))).collect())
    }

    /// The files of what has changed
    pub fn save(&mut self) -> io::Result<()> {
        self.chats.sort_by_key(|c| (!c.pinned, std::cmp::Reverse(c.time)));
        let text = self.chats.iter().map(|c| {
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                c.id,
                kind(c.kind),
                c.unread,
                flag(c.muted),
                flag(c.write),
                flag(c.pinned),
                c.time,
                flag(c.out),
                escape(&c.title),
                // a line of the list, no more
                escape(&c.text.chars().take(80).collect::<String>())
            )
        });
        let text = text.collect();
        self.write("chats", text)?;
        let ids: Vec<i64> = self.histories.keys().copied().collect();
        for id in ids {
            let read_out = self.chat(id).map_or(0, |c| c.read_out);
            let h = self.histories.get_mut(&id).unwrap();
            if h.used != self.clock && h.msgs.len() > KEEP {
                h.msgs.drain(..h.msgs.len() - KEEP);
                h.more = true;
            }
            let mut text = format!("H\t{}\n", flag(h.more));
            for m in &h.msgs {
                let state = match m.out {
                    false => "in",
                    true if m.id <= read_out => "read",
                    true => "sent",
                };
                text += &format!("{}\t{}\t{}\t{state}\t{}\t{}\n", m.id, flag(m.out), m.time, escape(&m.from), escape(&m.text));
            }
            self.write(&file_of(id), text)?;
        }
        Ok(())
    }
}

fn insert(msgs: &mut Vec<Msg>, m: Msg) {
    match msgs.binary_search_by_key(&m.id, |o| o.id) {
        Ok(i) => msgs[i] = m,
        Err(i) => msgs.insert(i, m),
    }
}

/// Never half a file
pub fn replace(path: &Path, text: &str) -> io::Result<()> {
    let new = path.with_file_name(format!(".{}", path.file_name().unwrap_or_default().to_string_lossy()));
    fs::write(&new, text)?;
    fs::rename(&new, path)
}

/// The app's side
pub fn read_chats(dir: &Path) -> Vec<Chat> {
    let text = fs::read_to_string(dir.join("chats")).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let [id, k, unread, muted, write, pinned, time, out, title, text] = f[..] else { return None };
            Some(Chat {
                id: id.parse().ok()?,
                kind: [Kind::User, Kind::Group, Kind::Channel].into_iter().find(|x| kind(*x) == k)?,
                title: unescape(title),
                unread: unread.parse().ok()?,
                muted: muted == "1",
                write: write == "1",
                pinned: pinned == "1",
                time: time.parse().ok()?,
                out: out == "1",
                text: unescape(text),
                last: 0,
                read_out: 0,
            })
        })
        .collect()
}

/// None: not there yet
pub fn read_history(dir: &Path, chat: i64) -> Option<(Vec<(Msg, State)>, bool)> {
    let text = fs::read_to_string(dir.join(file_of(chat))).ok()?;
    let mut lines = text.lines();
    let more = lines.next()? == "H\t1";
    let msgs = lines.filter_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        let [id, out, time, state, from, text] = f[..] else { return None };
        let m = Msg { id: id.parse().ok()?, out: out == "1", time: time.parse().ok()?, from: unescape(from), text: unescape(text) };
        let state = match state {
            "read" => State::Read,
            "sent" => State::Sent,
            _ => State::In,
        };
        Some((m, state))
    });
    Some((msgs.collect(), more))
}

pub fn read_contacts(dir: &Path) -> Vec<(i64, String)> {
    let text = fs::read_to_string(dir.join("contacts")).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once('\t')).filter_map(|(id, n)| Some((id.parse().ok()?, unescape(n)))).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fbshell-telegram-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn chat(id: i64, last: i32) -> Chat {
        Chat {
            id,
            kind: Kind::User,
            title: format!("chat\t{id}"),
            unread: 0,
            muted: false,
            write: true,
            pinned: false,
            time: last as i64,
            out: false,
            text: "old".into(),
            last,
            read_out: 0,
        }
    }

    fn msg(id: i32, out: bool) -> Msg {
        Msg { id, out, time: id as i64, from: String::new(), text: format!("text {id}\nline\\2") }
    }

    fn ids(m: &Model, chat: i64) -> Vec<i32> {
        m.histories[&chat].msgs.iter().map(|m| m.id).collect()
    }

    #[test]
    fn new_messages_count_once() {
        let mut m = Model::new(&folder("new"));
        assert_eq!(m.arrived(7, msg(1, false), false), New::Unknown);
        m.put(chat(7, 10));
        assert_eq!(m.arrived(7, msg(11, false), false), New::Notify);
        // again, as after the connection was lost
        assert_eq!(m.arrived(7, msg(11, false), false), New::Quiet);
        assert_eq!(m.unread(), 1);
        assert_eq!(m.arrived(7, msg(12, true), false), New::Quiet);
        assert_eq!(m.arrived(7, msg(13, false), true), New::Quiet);
        assert_eq!(m.unread(), 2);
        m.chat(7).unwrap().muted = true;
        assert_eq!(m.arrived(7, msg(14, false), false), New::Quiet);
        assert_eq!(m.unread(), 0);
        m.read(7, 0);
        assert_eq!(m.chat(7).unwrap().unread, 0);
    }

    #[test]
    fn files_give_back_the_same() {
        let d = folder("files");
        let mut m = Model::new(&d);
        m.put(chat(1, 5));
        m.put(chat(-1_000_000_000_002, 9));
        m.put(Chat { pinned: true, ..chat(3, 1) });
        m.history(1, vec![msg(5, true), msg(4, true), msg(3, false)], false, true);
        m.read_by_them(1, 4);
        m.save().unwrap();
        let c = read_chats(&d);
        // the pinned one, then the newest
        assert_eq!(c.iter().map(|c| c.id).collect::<Vec<_>>(), [3, -1_000_000_000_002, 1]);
        assert_eq!(c[2].title, "chat\t1");
        let (msgs, more) = read_history(&d, 1).unwrap();
        assert!(more);
        assert_eq!(msgs.iter().map(|m| (m.0.id, m.1)).collect::<Vec<_>>(), [(3, State::In), (4, State::Read), (5, State::Sent)]);
        assert_eq!(msgs[0].0, msg(3, false));
        assert!(read_history(&d, 3).is_none());
        m.contacts(vec![(2, "Béa".into()), (1, "anna".into())]).unwrap();
        assert_eq!(read_contacts(&d), [(1, "anna".into()), (2, "Béa".into())]);
        m.forget(true);
        assert!(read_chats(&d).is_empty() && read_history(&d, 1).is_none() && read_contacts(&d).is_empty());
        // and written again after that
        m.put(chat(1, 5));
        m.save().unwrap();
        assert_eq!(read_chats(&d).len(), 1);
    }

    #[test]
    fn histories_have_no_gaps() {
        let mut m = Model::new(&folder("gaps"));
        m.put(chat(1, 5));
        m.history(1, (1..=5).map(|i| msg(i, false)).collect(), false, false);
        // the newest again: 4 was deleted meanwhile, 3 is where they meet
        m.history(1, vec![msg(3, false), msg(5, false), msg(6, false)], false, true);
        assert_eq!(ids(&m, 1), [1, 2, 3, 5, 6]);
        assert!(!m.histories[&1].more);
        // far ahead: what lies between is not known
        m.history(1, vec![msg(20, false), msg(21, false)], false, true);
        assert_eq!(ids(&m, 1), [20, 21]);
        assert!(m.histories[&1].more);
        m.history(1, vec![msg(18, false), msg(19, false)], true, false);
        assert_eq!(ids(&m, 1), [18, 19, 20, 21]);
        assert!(!m.histories[&1].more);
    }

    #[test]
    fn deleted_and_edited() {
        let mut m = Model::new(&folder("deleted"));
        let channel = -1_000_000_000_005;
        for id in [1, -2, channel] {
            m.put(chat(id, 8));
            m.history(id, vec![msg(7, false), msg(8, false)], false, false);
        }
        m.deleted(None, &[8]);
        assert_eq!((ids(&m, 1), ids(&m, -2), ids(&m, channel)), (vec![7], vec![7], vec![7, 8]));
        assert_eq!(m.chat(1).unwrap().text, msg(7, false).text);
        m.deleted(Some(channel), &[7, 8]);
        assert!(ids(&m, channel).is_empty());
        assert_eq!(m.chat(channel).unwrap().text, "(deleted)");
        m.edited(1, Msg { text: "better".into(), ..msg(7, false) });
        assert_eq!(m.histories[&1].msgs[0].text, "better");
        // an old one that is new again does not count
        assert_eq!(m.arrived(1, msg(8, false), false), New::Quiet);
    }

    #[test]
    fn keeps_few_chats() {
        let d = folder("few");
        let mut m = Model::new(&d);
        for id in 1..=OPEN as i64 + 2 {
            m.put(chat(id, 1));
            m.history(id, vec![msg(1, false)], false, false);
            m.save().unwrap();
        }
        assert_eq!(m.histories.len(), OPEN);
        assert!(read_history(&d, 1).is_none() && read_history(&d, OPEN as i64 + 2).is_some());
    }
}

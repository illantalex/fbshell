//! The messages on the phone: a text file with one line for each thing that happened. Only the
//! service writes it, the app reads it. A line counts once it is complete, and it is on the
//! card before the modem is told to delete anything.
//!
//! Fields are separated by tabs:
//!   M id key in|out state time reference total seq number text
//!   S id state          a message's new state
//!   D id                deleted
//!   K key               seen and deleted here, but perhaps still in the modem
//!   N number name
//!   O option value

use crate::pdu::Part;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    New,
    Read,
    Sending,
    Sent,
    Failed,
    /// the modem did not say whether it went out
    Unknown,
}

const STATES: [(State, &str); 6] = [
    (State::New, "new"),
    (State::Read, "read"),
    (State::Sending, "sending"),
    (State::Sent, "sent"),
    (State::Failed, "failed"),
    (State::Unknown, "unknown"),
];

impl State {
    fn name(self) -> &'static str {
        STATES.iter().find(|s| s.0 == self).unwrap().1
    }

    fn parse(s: &str) -> Option<State> {
        STATES.iter().find(|x| x.1 == s).map(|x| x.0)
    }
}

/// What the modem had in one place, or a whole message written here
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// of the modem's message; 0 for those written here
    pub key: u64,
    pub out: bool,
    pub state: State,
    pub time: i64,
    pub part: Option<Part>,
    pub number: String,
    pub text: String,
}

/// A message as it is read: its parts put together
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub ids: Vec<u32>,
    pub out: bool,
    pub state: State,
    pub time: i64,
    pub number: String,
    pub text: String,
    /// parts that have not come
    pub missing: usize,
}

#[derive(Default)]
pub struct Store {
    pub entries: BTreeMap<u32, Entry>,
    pub names: HashMap<String, String>,
    options: HashMap<String, String>,
    keys: HashSet<u64>,
    lines: usize,
}

pub fn key(pdu: &str) -> u64 {
    // FNV-1a; 0 is for messages without one
    pdu.trim().bytes().fold(0xcbf29ce484222325, |h: u64, b| (h ^ b as u64).wrapping_mul(0x100000001b3)).max(1)
}

/// Numbers that belong together: the same one with and without the country's code
pub fn person(number: &str) -> &str {
    let digits = number.trim_start_matches('+');
    if digits.len() >= 10 && digits.bytes().all(|b| b.is_ascii_digit()) {
        &digits[digits.len() - 9..]
    } else {
        number
    }
}

pub fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").replace('\r', "\\r")
}

pub fn unescape(s: &str) -> String {
    let (mut out, mut it) = (String::new(), s.chars());
    while let Some(c) = it.next() {
        out.push(match c {
            '\\' => match it.next() {
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                Some(c) => c,
                None => break,
            },
            c => c,
        });
    }
    out
}

impl Entry {
    fn line(&self, id: u32) -> String {
        let p = self.part.unwrap_or(Part { reference: 0, total: 0, seq: 0 });
        let way = if self.out { "out" } else { "in" };
        format!(
            "M\t{id}\t{:x}\t{way}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.key,
            self.state.name(),
            self.time,
            p.reference,
            p.total,
            p.seq,
            escape(&self.number),
            escape(&self.text)
        )
    }
}

impl Store {
    pub fn load(path: &Path) -> Store {
        let mut s = Store::default();
        let text = String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned();
        for line in text.split_inclusive('\n').filter_map(|l| l.strip_suffix('\n')) {
            s.lines += 1;
            s.apply(line);
        }
        s
    }

    /// Lines it does not know, or broken ones, change nothing
    fn apply(&mut self, line: &str) -> Option<()> {
        let f: Vec<&str> = line.split('\t').collect();
        match f[..] {
            ["M", id, key, way, state, time, reference, total, seq, number, text] => {
                let part = Part { reference: reference.parse().ok()?, total: total.parse().ok()?, seq: seq.parse().ok()? };
                if part.total > 0 && !(1..=part.total).contains(&part.seq) {
                    return None;
                }
                let e = Entry {
                    key: u64::from_str_radix(key, 16).ok()?,
                    out: way == "out",
                    state: State::parse(state)?,
                    time: time.parse().ok()?,
                    part: (part.total > 0).then_some(part),
                    number: unescape(number),
                    text: unescape(text),
                };
                self.keys.insert(e.key);
                self.entries.insert(id.parse().ok()?, e);
            }
            ["S", id, state] => self.entries.get_mut(&id.parse().ok()?)?.state = State::parse(state)?,
            ["D", id] => drop(self.entries.remove(&id.parse().ok()?)),
            ["K", key] => drop(self.keys.insert(u64::from_str_radix(key, 16).ok()?)),
            ["N", number, ""] => drop(self.names.remove(&unescape(number))),
            ["N", number, name] => drop(self.names.insert(unescape(number), unescape(name))),
            ["O", option, value] => drop(self.options.insert(option.into(), value.into())),
            _ => return None,
        }
        Some(())
    }

    /// Settings of the app that the service needs: on or off
    pub fn option(&self, name: &str, default: bool) -> bool {
        self.options.get(name).map_or(default, |v| v == "1")
    }

    pub fn knows(&self, key: u64) -> bool {
        self.keys.contains(&key)
    }

    pub fn name(&self, number: &str) -> Option<&str> {
        self.names.get(person(number)).map(String::as_str)
    }

    /// Oldest first
    pub fn messages(&self) -> Vec<Message> {
        struct Open<'a> {
            first: &'a Entry,
            parts: Vec<Option<(u32, &'a Entry)>>,
        }
        let mut open: Vec<Open> = Vec::new();
        for (id, e) in &self.entries {
            let Some(p) = e.part else {
                open.push(Open { first: e, parts: vec![Some((*id, e))] });
                continue;
            };
            let at = p.seq as usize - 1;
            // the sender's numbers come around again, so the parts must be from the same day
            let found = open.iter_mut().rev().find(|o| {
                o.first.part.is_some_and(|q| (q.reference, q.total) == (p.reference, p.total))
                    && (o.first.out, &o.first.number) == (e.out, &e.number)
                    && o.first.time.abs_diff(e.time) < 86400
                    && o.parts[at].is_none()
            });
            match found {
                Some(o) => o.parts[at] = Some((*id, e)),
                None => {
                    let mut parts = vec![None; p.total as usize];
                    parts[at] = Some((*id, e));
                    open.push(Open { first: e, parts });
                }
            }
        }
        let mut v: Vec<Message> = open
            .into_iter()
            .map(|o| {
                let there: Vec<_> = o.parts.iter().flatten().collect();
                Message {
                    ids: there.iter().map(|p| p.0).collect(),
                    out: o.first.out,
                    state: there.iter().map(|p| p.1.state).find(|s| *s == State::New).unwrap_or(o.first.state),
                    time: there.iter().map(|p| p.1.time).min().unwrap_or(0),
                    number: o.first.number.clone(),
                    text: o.parts.iter().map(|p| p.map_or("[...]", |p| &p.1.text)).collect(),
                    missing: o.parts.iter().filter(|p| p.is_none()).count(),
                }
            })
            .collect();
        v.sort_by_key(|m| m.time);
        v
    }

    pub fn unread(&self) -> usize {
        self.messages().iter().filter(|m| m.state == State::New).count()
    }
}

/// The service's side: changes go to the file and the card first, then count
pub struct Writer {
    file: File,
    path: PathBuf,
    pub store: Store,
}

impl Writer {
    pub fn open(path: &Path) -> io::Result<Writer> {
        if let Some(dir) = path.parent() {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let store = Store::load(path);
        // the end of a line that was cut off by a crash must not spoil the next one
        let whole = fs::read(path).map_or(true, |b| b.is_empty() || b.ends_with(b"\n"));
        let mut w = Writer { file: append(path)?, path: path.into(), store };
        if !whole || w.store.lines > 2 * (w.store.entries.len() + w.store.keys.len() + w.store.names.len()) + 100 {
            w.rewrite()?;
        }
        Ok(w)
    }

    /// The same without what is over
    fn rewrite(&mut self) -> io::Result<()> {
        let new = self.path.with_extension("new");
        let _ = fs::remove_file(&new);
        let mut text: String = self.store.entries.iter().map(|(id, e)| e.line(*id)).collect();
        let used: HashSet<u64> = self.store.entries.values().map(|e| e.key).collect();
        self.store.keys.difference(&used).for_each(|k| text += &format!("K\t{k:x}\n"));
        self.store.names.iter().for_each(|(n, name)| text += &format!("N\t{}\t{}\n", escape(n), escape(name)));
        self.store.options.iter().for_each(|(o, v)| text += &format!("O\t{o}\t{v}\n"));
        let mut f = append(&new)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        fs::rename(&new, &self.path)?;
        File::open(self.path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
        self.store.lines = text.lines().count();
        self.file = f;
        Ok(())
    }

    /// Several lines at once: on the card when this returns
    fn put(&mut self, text: String) -> io::Result<()> {
        if let Err(e) = self.file.write_all(text.as_bytes()).and_then(|_| self.file.sync_data()) {
            // what got through is unknown: start from what counts
            let _ = self.rewrite();
            return Err(e);
        }
        for line in text.lines() {
            self.store.lines += 1;
            self.store.apply(line);
        }
        Ok(())
    }

    pub fn add(&mut self, new: &[Entry]) -> io::Result<u32> {
        let first = self.store.entries.keys().last().map_or(1, |id| id + 1);
        self.put(new.iter().zip(first..).map(|(e, id)| e.line(id)).collect())?;
        Ok(first)
    }

    pub fn set(&mut self, ids: &[u32], state: State) -> io::Result<()> {
        self.put(ids.iter().map(|id| format!("S\t{id}\t{}\n", state.name())).collect())
    }

    pub fn delete(&mut self, ids: &[u32]) -> io::Result<()> {
        self.put(ids.iter().map(|id| format!("D\t{id}\n")).collect())
    }

    pub fn rename(&mut self, number: &str, name: &str) -> io::Result<()> {
        self.put(format!("N\t{}\t{}\n", escape(person(number)), escape(name.trim())))
    }

    pub fn set_option(&mut self, name: &str, on: bool) -> io::Result<()> {
        self.put(format!("O\t{name}\t{}\n", on as u8))
    }
}

fn append(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).create(true).mode(0o600).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn path(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("messages-{}-{name}", std::process::id())).join("messages");
        let _ = fs::remove_dir_all(p.parent().unwrap());
        p
    }

    fn entry(key: u64, number: &str, time: i64, text: &str) -> Entry {
        Entry { key, out: false, state: State::New, time, part: None, number: number.into(), text: text.into() }
    }

    fn part(key: u64, time: i64, reference: u16, total: u8, seq: u8, text: &str) -> Entry {
        Entry { part: Some(Part { reference, total, seq }), ..entry(key, "+491111111111", time, text) }
    }

    #[test]
    fn remembers() {
        let p = path("remembers");
        let mut w = Writer::open(&p).unwrap();
        let text = "tab\there, two\nlines\\n \r ї 😀";
        assert_eq!(w.add(&[entry(7, "+380441234567", 50, text), entry(8, "Info", 40, "x")]).unwrap(), 1);
        w.rename("+380441234567", " Оля ").unwrap();
        w.set(&[2], State::Read).unwrap();
        for _ in 0..2 {
            let s = Store::load(&p);
            let m = s.messages();
            assert_eq!((m[0].text.as_str(), m[0].state, m[1].text.as_str(), m[1].state), ("x", State::Read, text, State::New));
            assert_eq!((s.unread(), s.name("0441234567"), s.name("Info")), (1, Some("Оля"), None));
            assert!(s.knows(7) && !s.knows(9));
            w.rewrite().unwrap();
        }
        // deleted ones do not come back from the modem, and the next one gets a number of its own
        w.delete(&[1]).unwrap();
        w.rewrite().unwrap();
        w.rename("+380441234567", "").unwrap();
        let mut w = Writer::open(&p).unwrap();
        assert!(w.store.knows(7) && w.store.entries.len() == 1 && w.store.names.is_empty());
        assert_eq!(w.add(&[entry(9, "1", 1, "")]).unwrap(), 3);
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn survives_a_cut_off_line() {
        let p = path("cut");
        Writer::open(&p).unwrap().add(&[entry(1, "1", 1, "first"), entry(2, "2", 2, "second")]).unwrap();
        let whole = fs::read(&p).unwrap();
        let first = whole.iter().position(|b| *b == b'\n').unwrap() + 1;
        for n in first..whole.len() {
            fs::write(&p, &whole[..n]).unwrap();
            let mut w = Writer::open(&p).unwrap();
            assert!(w.store.entries.len() == 1 && !w.store.knows(2), "{n}");
            w.add(&[entry(3, "3", 3, "third")]).unwrap();
            let texts: Vec<_> = Store::load(&p).messages().into_iter().map(|m| m.text).collect();
            assert_eq!(texts, ["first", "third"]);
        }
        fs::write(&p, b"M\t1\nnonsense\n\xff\xfe\n\nS\t9\tnew\nD\tx\nM\t1\t1\tin\tnew\t1\t0\t2\t9\t1\tx\n").unwrap();
        Store::load(&p).messages();
    }

    #[test]
    fn parts() {
        let p = path("parts");
        let mut w = Writer::open(&p).unwrap();
        // in the wrong order, the last one missing, and the same reference a week later
        w.add(&[part(1, 102, 5, 3, 2, "B"), part(2, 100, 5, 3, 1, "A"), part(3, 700_000, 5, 3, 1, "later ")]).unwrap();
        let m = w.store.messages();
        assert_eq!((m.len(), m[0].text.as_str(), m[0].missing, m[0].time), (2, "AB[...]", 1, 100));
        assert_eq!((m[1].text.as_str(), m[1].missing), ("later [...][...]", 2));
        w.set(&[1, 2], State::Read).unwrap();
        w.add(&[part(4, 103, 5, 3, 3, "C")]).unwrap();
        let m = w.store.messages();
        assert_eq!((m[0].text.as_str(), m[0].missing, m[0].state, &m[0].ids[..]), ("ABC", 0, State::New, &[2, 1, 4][..]));
        // one that came twice starts another message, it does not replace anything
        w.add(&[part(5, 104, 5, 3, 3, "C")]).unwrap();
        assert_eq!(w.store.messages().len(), 3);
    }

    #[test]
    fn persons() {
        assert_eq!(person("+380441234567"), person("0441234567"));
        assert_ne!(person("15555"), person("25555"));
        assert_eq!((person("Info"), person("+12345")), ("Info", "+12345"));
    }
}

//! The login, in a file that only root can read: whoever has its keys is logged in. It changes
//! seldom; what the library remembers of chats stays in memory and comes again with the list.

use crate::store::replace;
use grammers_session::storages::{MemorySession, MemorySessionError};
use grammers_session::types::{DcOption, PeerAuth, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session, SessionData};
use std::fs;
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct FileSession {
    memory: MemorySession,
    path: PathBuf,
    saved: Mutex<Saved>,
}

#[derive(Default)]
struct Saved {
    home: i32,
    dcs: Vec<DcOption>,
    /// id and access hash
    me: Option<(i64, i64)>,
    text: String,
    /// logged out: nothing is written any more
    closed: bool,
}

impl Saved {
    fn text(&self) -> String {
        let mut s = format!("home {}\n", self.home);
        for d in &self.dcs {
            let key: String = d.auth_key.iter().flatten().map(|b| format!("{b:02x}")).collect();
            s += &format!("dc {} {} {} {key}\n", d.id, d.ipv4, d.ipv6);
        }
        if let Some((id, hash)) = self.me {
            s += &format!("me {id} {hash}\n");
        }
        s
    }

    fn parse(text: &str) -> Saved {
        let mut s = Saved { text: text.into(), ..Saved::default() };
        for line in text.lines() {
            let f: Vec<&str> = line.split(' ').collect();
            match f[..] {
                ["home", n] => s.home = n.parse().unwrap_or(0),
                ["dc", id, v4, v6, key] => {
                    let bytes: Option<Vec<u8>> = (0..key.len() / 2).map(|i| u8::from_str_radix(key.get(2 * i..2 * i + 2)?, 16).ok()).collect();
                    let auth_key = bytes.and_then(|b| b.try_into().ok());
                    if let (Ok(id), Ok(ipv4), Ok(ipv6)) = (id.parse(), v4.parse(), v6.parse()) {
                        s.dcs.push(DcOption { id, ipv4, ipv6, auth_key });
                    }
                }
                ["me", id, hash] => s.me = id.parse().ok().zip(hash.parse().ok()),
                _ => {}
            }
        }
        s
    }
}

/// For the keys and the api_hash: nobody else may look, and a flat battery must not take it
pub fn write_secret(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        // made with its permissions, before anything is in it
        let new = dir.join(format!(".{}", path.file_name().unwrap_or_default().to_string_lossy()));
        let _ = fs::remove_file(&new);
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    }
    replace(path, text)?;
    fs::File::open(path)?.sync_all()
}

impl FileSession {
    pub fn open(path: &Path, server: Option<DcOption>) -> FileSession {
        let saved = Saved::parse(&fs::read_to_string(path).unwrap_or_default());
        let mut data = SessionData::default();
        if let Some(s) = server {
            data.home_dc = s.id;
            data.dc_options.insert(s.id, s);
        }
        if saved.home != 0 {
            data.home_dc = saved.home;
        }
        for d in &saved.dcs {
            data.dc_options.insert(d.id, d.clone());
        }
        if let Some((id, hash)) = saved.me {
            let me = PeerInfo::User { id, auth: Some(PeerAuth::from_hash(hash)), bot: Some(false), is_self: Some(true) };
            data.peer_infos.insert(PeerId::self_user(), me.clone());
            data.peer_infos.insert(me.id(), me);
        }
        let saved = Saved { home: data.home_dc, ..saved };
        FileSession { memory: data.into(), path: path.into(), saved: Mutex::new(saved) }
    }

    pub fn me(&self) -> Option<i64> {
        self.saved.lock().unwrap().me.map(|m| m.0)
    }

    /// Logged out
    pub fn close(&self) {
        let mut s = self.saved.lock().unwrap();
        (s.me, s.closed) = (None, true);
        let _ = fs::remove_file(&self.path);
    }

    fn change(&self, f: impl FnOnce(&mut Saved)) {
        let mut s = self.saved.lock().unwrap();
        if s.closed {
            return;
        }
        f(&mut s);
        let text = s.text();
        if text != s.text {
            match write_secret(&self.path, &text) {
                Ok(()) => s.text = text,
                Err(e) => eprintln!("cannot keep the login: {e}"),
            }
        }
    }
}

type Answer<'a, T> = BoxFuture<'a, Result<T, MemorySessionError>>;

impl Session for FileSession {
    type Error = MemorySessionError;

    fn home_dc_id(&self) -> Result<i32, MemorySessionError> {
        self.memory.home_dc_id()
    }

    fn set_home_dc_id(&self, dc_id: i32) -> Answer<'_, ()> {
        self.change(|s| s.home = dc_id);
        self.memory.set_home_dc_id(dc_id)
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, MemorySessionError> {
        self.memory.dc_option(dc_id)
    }

    fn set_dc_option(&self, d: &DcOption) -> Answer<'_, ()> {
        self.change(|s| {
            s.dcs.retain(|o| o.id != d.id);
            s.dcs.push(d.clone());
            s.dcs.sort_by_key(|d| d.id);
        });
        self.memory.set_dc_option(d)
    }

    fn peer(&self, peer: PeerId) -> Answer<'_, Option<PeerInfo>> {
        self.memory.peer(peer)
    }

    fn cache_peer(&self, peer: PeerInfo) -> Answer<'_, ()> {
        if let PeerInfo::User { id, auth: Some(auth), is_self: Some(true), .. } = peer {
            self.change(|s| s.me = Some((id, auth.hash())));
        }
        self.memory.cache_peer(peer)
    }

    fn updates_state(&self) -> Answer<'_, UpdatesState> {
        self.memory.updates_state()
    }

    fn set_update_state(&self, update: UpdateState) -> Answer<'_, ()> {
        self.memory.set_update_state(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::folder;

    #[test]
    fn is_kept() {
        let path = folder("session").join("deeper/session");
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let s = FileSession::open(&path, None);
            assert_eq!((s.home_dc_id().unwrap(), s.me()), (2, None));
            let mut dc = s.dc_option(4).unwrap().unwrap();
            dc.auth_key = Some(std::array::from_fn(|i| i as u8));
            s.set_dc_option(&dc).await.unwrap();
            s.set_home_dc_id(4).await.unwrap();
            let other = PeerInfo::User { id: 8, auth: Some(PeerAuth::from_hash(1)), bot: None, is_self: Some(false) };
            s.cache_peer(other).await.unwrap();
            let me = PeerInfo::User { id: 7, auth: Some(PeerAuth::from_hash(-55)), bot: None, is_self: Some(true) };
            s.cache_peer(me).await.unwrap();

            let s = FileSession::open(&path, None);
            assert_eq!((s.home_dc_id().unwrap(), s.me()), (4, Some(7)));
            assert_eq!(s.dc_option(4).unwrap(), Some(dc));
            assert!(s.dc_option(1).unwrap().is_some());
            let me = s.peer_ref(PeerId::user_unchecked(7)).await.unwrap().unwrap();
            assert_eq!(me.auth.hash(), -55);
            assert!(s.peer(PeerId::self_user()).await.unwrap().is_some());
        });
        mode(&path);
        let s = FileSession::open(&path, None);
        s.close();
        rt.block_on(s.set_home_dc_id(1)).unwrap();
        assert!(!path.exists() && s.me().is_none());
    }

    fn mode(path: &Path) {
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn broken_file() {
        let s = Saved::parse("home x\ndc 1 2\ndc 2 1.2.3.4:443 [::1]:443 zz\nme 5\n");
        assert_eq!((s.home, s.dcs.len(), s.me), (0, 1, None));
        assert!(s.dcs[0].auth_key.is_none());
        assert!(Saved::parse("dc 2 1.2.3.4:443 [::1]:443 é\n").dcs[0].auth_key.is_none());
    }
}

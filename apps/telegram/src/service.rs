//! The service: the only one that talks to Telegram. It stays connected, keeps the chats (see
//! store.rs), vibrates for new messages, and does what the app asks.
//!
//! The app asks over a socket: one line with fields separated by tabs, the answer is one line,
//! "ok ..." or "error ...".

use crate::convert::{self, Defaults, Names};
use crate::session::{write_secret, FileSession};
use crate::store::{Chat, Model, Msg, New};
use fbshell_sdk::service::vibrate;
use fbshell_sdk::text::{escape, unescape};
use grammers_client::client::PasswordToken;
use grammers_client::message::InputMessage;
use grammers_client::{Client, InvocationError, SignInError};
use grammers_mtsender::{ConnectionParams, SenderPool, SenderPoolFatHandle, UpdatesConfiguration};
use grammers_session::types::{DcOption, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState};
use grammers_session::updates::UpdatesLike;
use grammers_session::Session;
use grammers_tl_types as tl;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tl::enums::Update as U;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, Notify};
use tokio::time::timeout;

/// Chats in the list
const CHATS: i32 = 100;
/// Messages that are loaded at once
const PAGE: i32 = 40;
/// For an answer to what the app asked
const PATIENCE: Duration = Duration::from_secs(60);
/// The password takes the phone's processor a while
const LOGIN: Duration = Duration::from_secs(240);
/// Away for longer, the lists are loaded again instead of what happened one by one
const LONG: Duration = Duration::from_secs(600);

pub struct Paths {
    /// the login, for good
    dir: PathBuf,
    /// the chats, in memory
    pub chats: PathBuf,
    pub socket: PathBuf,
    pub status: PathBuf,
    /// another server than Telegram's own, for tests
    server: Option<DcOption>,
}

impl Paths {
    pub fn new() -> Paths {
        let env = |name: &str| std::env::var_os(format!("FBSHELL_TELEGRAM_{name}"));
        let run = env("RUN").map_or("/run".into(), PathBuf::from);
        let server = env("SERVER").and_then(|s| s.to_str()?.parse().ok());
        Paths {
            dir: env("DIR").map_or("/var/lib/fbshell/telegram".into(), PathBuf::from),
            chats: run.join("fbshell-telegram.d"),
            socket: run.join("fbshell-telegram.sock"),
            status: run.join("fbshell-telegram"),
            server: server.map(|ipv4| DcOption { id: 2, ipv4, ipv6: "[::1]:443".parse().unwrap(), auth_key: None }),
        }
    }
}

/// What one has from my.telegram.org, and the app's options
#[derive(Clone, Default, PartialEq, Debug)]
struct Conf {
    api: Option<(i32, String)>,
    vibrate: bool,
}

impl Conf {
    fn parse(text: &str) -> Conf {
        let get = |name: &str| text.lines().filter_map(|l| l.split_once('=')).find(|l| l.0.trim() == name).map(|l| l.1.trim());
        let api = get("api_id").and_then(|i| i.parse().ok()).zip(get("api_hash").map(str::to_string));
        Conf { api, vibrate: get("vibrate") != Some("0") }
    }

    fn text(&self) -> String {
        let api = self.api.as_ref().map_or(String::new(), |(i, h)| format!("api_id={i}\napi_hash={h}\n"));
        format!("{api}vibrate={}\n", self.vibrate as u8)
    }
}

/// A connection, from the api_id on; the login comes later
#[derive(Clone)]
struct Link {
    client: Client,
    handle: SenderPoolFatHandle,
    session: Arc<FileSession>,
}

/// The code that Telegram has sent
struct Code {
    phone: String,
    hash: String,
    email: bool,
}

struct Now {
    state: &'static str,
    /// where the code went, or why there is no connection
    hint: String,
    who: String,
    conf: Conf,
    link: Option<Link>,
    code: Option<Code>,
    defaults: Defaults,
    names: Names,
    vibrated: Option<Instant>,
    written: String,
}

struct Service {
    paths: Paths,
    now: Mutex<Now>,
    model: Mutex<Model>,
    /// the login is complete, other settings, or somebody is waiting for the connection
    wake: Notify,
}

fn now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn say(e: &InvocationError) -> String {
    match e {
        InvocationError::Rpc(e) => convert::error(&e.name, e.value),
        InvocationError::Io(_) | InvocationError::Dropped(_) => "no connection to Telegram".into(),
        e => e.to_string(),
    }
}

/// Logged out, by another device or by Telegram
fn gone(e: &InvocationError) -> bool {
    matches!(e, InvocationError::Rpc(e) if e.code == 401 || e.is("AUTH_KEY_DUPLICATED"))
}

fn number(s: &str) -> Option<String> {
    let n: String = s.chars().filter(|c| !" -()/.".contains(*c)).collect();
    let digits = n.strip_prefix('+').or(n.strip_prefix("00"))?;
    ((7..=15).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())).then(|| format!("+{digits}"))
}

/// Within this time, or it is as good as no connection
async fn patient<T>(wait: Duration, f: impl std::future::Future<Output = Result<T, InvocationError>>) -> Result<T, String> {
    match timeout(wait, f).await {
        Ok(r) => r.map_err(|e| say(&e)),
        Err(_) => Err("Telegram does not answer".into()),
    }
}

enum End {
    LoggedOut,
    Settings,
}

impl Service {
    fn new(paths: Paths, conf: Conf) -> Service {
        let now = Now {
            state: "connecting",
            hint: String::new(),
            who: String::new(),
            conf,
            link: None,
            code: None,
            defaults: [false; 3],
            names: Names::new(),
            vibrated: None,
            written: String::new(),
        };
        Service { now: Mutex::new(now), model: Mutex::new(Model::new(&paths.chats)), wake: Notify::new(), paths }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap()
    }

    fn model(&self) -> MutexGuard<'_, Model> {
        self.model.lock().unwrap()
    }

    fn set(&self, state: &'static str, hint: impl Into<String>) {
        {
            let mut n = self.now();
            (n.state, n.hint) = (state, hint.into());
        }
        self.publish();
    }

    /// The status for the app and fbshell's status bar, and the chats
    fn publish(&self) {
        let unread = {
            let mut m = self.model();
            if let Err(e) = m.save() {
                eprintln!("cannot write the chats: {e}");
            }
            m.unread()
        };
        let mut n = self.now();
        let text = format!(
            "state={}\nhint={}\nwho={}\nunread={unread}\nvibrate={}\npid={}\n",
            n.state,
            escape(&n.hint),
            escape(&n.who),
            n.conf.vibrate as u8,
            std::process::id()
        );
        if text != n.written && crate::store::replace(&self.paths.status, &text).is_ok() {
            n.written = text;
        }
    }

    fn ring(&self) {
        let mut n = self.now();
        // several at once, as after a while without a connection, are one
        if n.conf.vibrate && n.vibrated.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            n.vibrated = Some(Instant::now());
            drop(n);
            vibrate();
        }
    }

    fn link(&self) -> Result<Link, String> {
        self.now().link.clone().ok_or("not ready yet".to_string())
    }

    /// For what needs a login and a connection
    fn online(&self) -> Result<Link, String> {
        let state = self.now().state;
        match state {
            "ready" => self.link(),
            "offline" | "connecting" => Err("no connection to Telegram".into()),
            _ => Err("not logged in".into()),
        }
    }

    async fn learn(&self, link: &Link, users: &[tl::enums::User], chats: &[tl::enums::Chat]) {
        convert::learn(&mut self.now().names, users, chats);
        let peers = users.iter().map(PeerInfo::from).chain(chats.iter().map(PeerInfo::from));
        let _ = link.session.cache_peers(peers.filter(|p| p.auth().is_some()).collect()).await;
    }

    async fn peer(&self, link: &Link, id: i64) -> Result<PeerRef, String> {
        let id = PeerId::from_bot_api_dialog_id(id).ok_or("no such chat")?;
        link.session.peer_ref(id).await.ok().flatten().ok_or("no such chat".to_string())
    }

    fn convert(&self, dialogs: &[tl::enums::Dialog], m: &[tl::enums::Message], u: &[tl::enums::User], c: &[tl::enums::Chat], me: i64) -> (Vec<Chat>, Vec<(i64, i32)>) {
        let n = self.now();
        convert::chats(dialogs, m, u, c, &n.names, &n.defaults, me, now())
    }

    /// The whole list of chats
    async fn load(&self, link: &Link) -> Result<(), InvocationError> {
        let mut defaults = [false; 3];
        use tl::enums::InputNotifyPeer as P;
        for (d, peer) in defaults.iter_mut().zip([P::InputNotifyUsers, P::InputNotifyChats, P::InputNotifyBroadcasts]) {
            let s = link.client.invoke(&tl::functions::account::GetNotifySettings { peer }).await?;
            *d = convert::muted(&s, now()).unwrap_or(false);
        }
        self.now().defaults = defaults;
        let request = tl::functions::messages::GetDialogs {
            exclude_pinned: false,
            folder_id: None,
            offset_date: 0,
            offset_id: 0,
            offset_peer: tl::enums::InputPeer::Empty,
            limit: CHATS,
            hash: 0,
        };
        use tl::enums::messages::Dialogs as D;
        let (dialogs, messages, users, chats) = match link.client.invoke(&request).await? {
            D::Dialogs(d) => (d.dialogs, d.messages, d.users, d.chats),
            D::Slice(d) => (d.dialogs, d.messages, d.users, d.chats),
            D::NotModified(_) => return Ok(()),
        };
        self.learn(link, &users, &chats).await;
        let me = link.session.me().unwrap_or(0);
        let (list, states) = self.convert(&dialogs, &messages, &users, &chats, me);
        for (id, pts) in states {
            let _ = link.session.set_update_state(UpdateState::Channel { id, pts }).await;
        }
        let news = {
            let mut m = self.model();
            let before: HashMap<i64, i32> = m.chats.iter().map(|c| (c.id, c.last)).collect();
            let news = list.iter().any(|c| !c.muted && !c.out && c.unread > 0 && before.get(&c.id).is_some_and(|l| *l < c.last));
            m.chats = list;
            news
        };
        if news {
            self.ring();
        }
        Ok(())
    }

    /// After the login, or the start
    async fn begin(&self, link: &Link) -> Result<(), InvocationError> {
        let me = link.client.invoke(&tl::functions::users::GetUsers { id: vec![tl::enums::InputUser::UserSelf] }).await?;
        if let Some(tl::enums::User::User(u)) = me.first() {
            self.now().who = convert::user_name(u);
        }
        // from here on the library notices what happens, the list comes after that
        let tl::enums::updates::State::State(s) = link.client.invoke(&tl::functions::updates::GetState {}).await?;
        let state = UpdatesState { pts: s.pts, qts: s.qts, date: s.date, seq: s.seq, channels: Vec::new() };
        let _ = link.session.set_update_state(UpdateState::All(state)).await;
        self.load(link).await
    }

    async fn contacts(&self, link: &Link) -> Result<(), InvocationError> {
        if let tl::enums::contacts::Contacts::Contacts(c) = link.client.invoke(&tl::functions::contacts::GetContacts { hash: 0 }).await? {
            self.learn(link, &c.users, &[]).await;
            let list = c.users.iter().filter_map(|u| match u {
                tl::enums::User::User(u) if !u.deleted => Some((u.id, convert::user_name(u))),
                _ => None,
            });
            if let Err(e) = self.model().contacts(list.collect()) {
                eprintln!("cannot write the contacts: {e}");
            }
        }
        Ok(())
    }

    /// One chat, when something happened in one that is not in the list; None: it is out of the way
    async fn look_up(&self, link: &Link, id: i64) -> Result<Option<Chat>, String> {
        let peer = self.peer(link, id).await?;
        let peers = vec![tl::types::InputDialogPeer { peer: peer.into() }.into()];
        let answer = patient(PATIENCE, link.client.invoke(&tl::functions::messages::GetPeerDialogs { peers })).await?;
        let tl::enums::messages::PeerDialogs::Dialogs(d) = answer;
        self.learn(link, &d.users, &d.chats).await;
        let (list, _) = self.convert(&d.dialogs, &d.messages, &d.users, &d.chats, link.session.me().unwrap_or(0));
        // Telegram also has an answer for chats that do not exist yet
        Ok(list.into_iter().find(|c| c.id == id && c.last > 0))
    }

    async fn arrived(&self, link: &Link, chat: i64, m: Msg, silent: bool) {
        let out = m.out;
        let what = self.model().arrived(chat, m, silent);
        let notify = match what {
            New::Unknown => match self.look_up(link, chat).await {
                Ok(Some(c)) => {
                    let notify = !c.muted && !out && !silent && c.unread > 0;
                    self.model().put(c);
                    notify
                }
                Ok(None) => false,
                Err(e) => {
                    eprintln!("a message in an unknown chat: {e}");
                    false
                }
            },
            New::Quiet => false,
            New::Notify => true,
        };
        if notify {
            self.ring();
        }
    }

    async fn update(&self, link: &Link, u: U) {
        let text = |m: &tl::enums::Message| convert::message(m, &self.now().names);
        let channel = |id: i64| PeerId::channel(id).and_then(|p| p.bot_api_dialog_id()).unwrap_or(0);
        let new = match u {
            U::NewMessage(u) => text(&u.message),
            U::NewChannelMessage(u) => text(&u.message),
            u => {
                let edited = match &u {
                    U::EditMessage(u) => text(&u.message),
                    U::EditChannelMessage(u) => text(&u.message),
                    _ => None,
                };
                let mut m = self.model();
                match u {
                    _ if edited.is_some() => edited.map(|(chat, msg, _)| m.edited(chat, msg)).unwrap_or(()),
                    U::DeleteMessages(u) => m.deleted(None, &u.messages),
                    U::DeleteChannelMessages(u) => m.deleted(Some(channel(u.channel_id)), &u.messages),
                    U::ReadHistoryInbox(u) => m.read(convert::id(&u.peer), u.still_unread_count),
                    U::ReadChannelInbox(u) => m.read(channel(u.channel_id), u.still_unread_count),
                    U::ReadHistoryOutbox(u) => m.read_by_them(convert::id(&u.peer), u.max_id),
                    U::ReadChannelOutbox(u) => m.read_by_them(channel(u.channel_id), u.max_id),
                    U::NotifySettings(u) => {
                        if let tl::enums::NotifyPeer::Peer(p) = &u.peer {
                            let defaults = self.now().defaults;
                            if let Some(c) = m.chat(convert::id(&p.peer)) {
                                c.muted = convert::muted(&u.notify_settings, now()).unwrap_or(convert::default_for(c.kind, &defaults));
                            }
                        }
                    }
                    _ => return,
                }
                None
            }
        };
        if let Some((chat, m, silent)) = new {
            self.arrived(link, chat, m, silent).await;
        }
        self.publish();
    }

    /// Until the next try, or until somebody asks
    async fn pause(&self, tries: &mut u32) {
        let wait = Duration::from_secs((5 << (*tries).min(5)).min(120));
        *tries += 1;
        let _ = timeout(wait, self.wake.notified()).await;
    }

    /// Logged in: stay connected
    async fn stay(&self, link: &Link, updates: mpsc::Receiver<UpdatesLike>, conf: &Conf) -> End {
        let changed = || self.now().conf.api != conf.api || link.session.me().is_none();
        let mut tries = 0;
        self.set("connecting", "");
        loop {
            match self.begin(link).await {
                Ok(()) => break,
                Err(e) if gone(&e) => return End::LoggedOut,
                Err(e) => {
                    eprintln!("the list of chats: {e}");
                    self.set("offline", say(&e));
                }
            }
            self.pause(&mut tries).await;
            if changed() {
                return End::Settings;
            }
        }
        self.set("ready", "");
        println!("ready");
        if let Err(e) = self.contacts(link).await {
            eprintln!("the contacts: {e}");
        }
        let mut stream = match link.client.stream_updates(updates, UpdatesConfiguration { catch_up: true }).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("no updates: {e}");
                return End::Settings;
            }
        };
        loop {
            match stream.next_raw().await {
                Ok((u, _, peers)) => {
                    {
                        let mut n = self.now();
                        for p in peers.iter_peers() {
                            if let (Some(id), Some(name)) = (p.id().bot_api_dialog_id(), p.name()) {
                                // a person's whole name is better, if it is known
                                n.names.entry(id).or_insert_with(|| name.to_string());
                            }
                        }
                    }
                    self.update(link, u).await;
                }
                // logged out here, which ends the connection too
                Err(_) if changed() => return End::Settings,
                Err(e) if gone(&e) => return End::LoggedOut,
                Err(e) => {
                    eprintln!("the connection: {e}");
                    self.set("offline", say(&e));
                    let (since, mut tries) = (Instant::now(), 0);
                    loop {
                        self.pause(&mut tries).await;
                        if changed() {
                            return End::Settings;
                        }
                        let back = if since.elapsed() > LONG {
                            self.load(link).await
                        } else {
                            link.client.invoke(&tl::functions::updates::GetState {}).await.map(drop)
                        };
                        match back {
                            Ok(()) => break,
                            Err(e) if gone(&e) => return End::LoggedOut,
                            Err(e) => self.set("offline", say(&e)),
                        }
                    }
                    if since.elapsed() > LONG {
                        self.model().forget(false);
                    }
                    self.set("ready", "");
                }
            }
        }
    }

    async fn telegram(&self) {
        let file = self.paths.dir.join("session");
        loop {
            let conf = self.now().conf.clone();
            let Some((api_id, _)) = conf.api.clone() else {
                self.set("app", "");
                self.wake.notified().await;
                continue;
            };
            let session = Arc::new(FileSession::open(&file, self.paths.server.clone()));
            let model = fs::read_to_string("/proc/device-tree/model").unwrap_or("Phone".into());
            let params = ConnectionParams {
                device_model: model.trim_end_matches('\0').into(),
                system_version: "Linux".into(),
                app_version: format!("fbshell {}", env!("CARGO_PKG_VERSION")),
                ..Default::default()
            };
            let SenderPool { runner, handle, updates } = SenderPool::with_configuration(session.clone(), api_id, params);
            let mut runner = tokio::spawn(runner.run());
            let link = Link { client: Client::new(handle.clone()), handle, session };
            self.now().link = Some(link.clone());
            if link.session.me().is_none() {
                self.set("phone", "");
            }
            while link.session.me().is_none() && self.now().conf.api == conf.api {
                self.wake.notified().await;
            }
            let end = if link.session.me().is_some() { self.stay(&link, updates, &conf).await } else { End::Settings };
            self.now().link = None;
            link.client.disconnect();
            if timeout(Duration::from_secs(5), &mut runner).await.is_err() {
                runner.abort();
            }
            if matches!(end, End::LoggedOut) {
                eprintln!("logged out by Telegram or another device");
                self.leave(&link);
            }
        }
    }

    fn leave(&self, link: &Link) {
        link.session.close();
        self.model().forget(true);
        let mut n = self.now();
        n.who.clear();
        n.names.clear();
        n.code = None;
    }

    fn keep(&self, f: impl FnOnce(&mut Conf)) -> Result<(), String> {
        let conf = {
            let mut c = self.now().conf.clone();
            f(&mut c);
            c
        };
        write_secret(&self.paths.dir.join("conf"), &conf.text()).map_err(|e| format!("the phone cannot store it: {e}"))?;
        self.now().conf = conf;
        Ok(())
    }

    /// Telegram says on which of its servers this account is
    async fn send_code(&self, link: &Link, request: &tl::functions::auth::SendCode) -> Result<tl::enums::auth::SentCode, InvocationError> {
        match link.client.invoke(request).await {
            Err(InvocationError::Rpc(e)) if e.code == 303 && e.value.is_some() => {
                let old = link.session.home_dc_id().unwrap_or(0);
                link.handle.disconnect_from_dc(old);
                let _ = link.session.set_home_dc_id(e.value.unwrap_or(2) as i32).await;
                link.client.invoke(request).await
            }
            r => r,
        }
    }

    async fn logged_in(&self, link: &Link, a: tl::enums::auth::Authorization) -> Result<String, String> {
        match a {
            tl::enums::auth::Authorization::Authorization(a) => {
                let tl::enums::User::User(u) = a.user else { return Err("Telegram did not say who you are".into()) };
                let me = PeerInfo::User { id: u.id, auth: u.access_hash.map(grammers_session::types::PeerAuth::from_hash), bot: Some(false), is_self: Some(true) };
                let _ = link.session.cache_peer(me).await;
                self.entered()
            }
            tl::enums::auth::Authorization::SignUpRequired(_) => Err("this number has no account: make one with Telegram's own app".into()),
        }
    }

    fn entered(&self) -> Result<String, String> {
        self.now().code = None;
        self.set("connecting", "");
        self.wake.notify_one();
        Ok(String::new())
    }

    async fn phone(&self, number: &str) -> Result<String, String> {
        let link = self.link()?;
        let (api_id, api_hash) = self.now().conf.api.clone().ok_or("first the api_id and api_hash")?;
        let off = tl::types::CodeSettings {
            allow_flashcall: false,
            current_number: false,
            allow_app_hash: false,
            allow_missed_call: false,
            allow_firebase: false,
            logout_tokens: None,
            token: None,
            app_sandbox: None,
            unknown_number: false,
        };
        let request = tl::functions::auth::SendCode { phone_number: number.into(), api_id, api_hash, settings: off.into() };
        use tl::enums::auth::{SentCode as S, SentCodeType as T};
        let sent = match patient(LOGIN, self.send_code(&link, &request)).await? {
            S::Code(c) => c,
            S::Success(s) => return self.logged_in(&link, s.authorization).await,
            S::PaymentRequired(_) => return Err("Telegram wants money for an SMS: log in with its own app first".into()),
        };
        let hint = match &sent.r#type {
            T::App(_) => "Telegram has sent the code to your other devices, as a message from Telegram".into(),
            T::Sms(_) => "Telegram has sent the code by SMS".into(),
            T::Call(_) => "Telegram calls and says the code".into(),
            T::MissedCall(c) => format!("the code is the end of the number that calls you: {}...", c.prefix),
            T::EmailCode(e) => format!("Telegram has sent the code to {}", e.email_pattern),
            T::SetUpEmailRequired(_) => return Err("Telegram wants an e-mail address: log in with its own app first".into()),
            T::FragmentSms(f) => format!("the code is at {}", f.url),
            _ => "Telegram has sent the code".into(),
        };
        let email = matches!(sent.r#type, T::EmailCode(_));
        self.now().code = Some(Code { phone: number.into(), hash: sent.phone_code_hash, email });
        self.set("code", hint);
        Ok(String::new())
    }

    async fn code(&self, code: &str) -> Result<String, String> {
        let link = self.link()?;
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let request = {
            let n = self.now();
            let c = n.code.as_ref().ok_or("first the number")?;
            let email = c.email.then(|| tl::types::EmailVerificationCode { code: code.clone() }.into());
            tl::functions::auth::SignIn {
                phone_number: c.phone.clone(),
                phone_code_hash: c.hash.clone(),
                phone_code: (!c.email).then_some(code),
                email_verification: email,
            }
        };
        match timeout(LOGIN, link.client.invoke(&request)).await {
            Ok(Ok(a)) => self.logged_in(&link, a).await,
            Ok(Err(e)) if e.is("SESSION_PASSWORD_NEEDED") => {
                let tl::enums::account::Password::Password(p) = patient(PATIENCE, link.client.invoke(&tl::functions::account::GetPassword {})).await?;
                self.set("password", p.hint.map_or(String::new(), |h| format!("Your hint: {h}")));
                Ok(String::new())
            }
            Ok(Err(e)) => {
                if e.is("PHONE_CODE_EXPIRED") {
                    self.now().code = None;
                    self.set("phone", "");
                }
                Err(say(&e))
            }
            Err(_) => Err("Telegram does not answer".into()),
        }
    }

    async fn password(&self, password: String) -> Result<String, String> {
        let link = self.link()?;
        let tl::enums::account::Password::Password(p) = patient(PATIENCE, link.client.invoke(&tl::functions::account::GetPassword {})).await?;
        // the library gives up with a panic when Telegram asks for something it does not know
        let client = link.client.clone();
        let check = tokio::spawn(async move { client.check_password(PasswordToken::new(p), password).await });
        match timeout(LOGIN, check).await {
            Ok(Ok(Ok(_))) => self.entered(),
            Ok(Ok(Err(SignInError::InvalidPassword(_)))) => Err("the password is wrong".into()),
            Ok(Ok(Err(SignInError::Other(e)))) => Err(say(&e)),
            Ok(Ok(Err(e))) => Err(e.to_string()),
            Ok(Err(_)) => Err("this kind of password is not known here".into()),
            Err(_) => Err("Telegram does not answer".into()),
        }
    }

    async fn history(&self, chat: i64, older: bool) -> Result<String, String> {
        let link = self.online()?;
        let peer = self.peer(&link, chat).await?;
        let offset_id = match older {
            true => self.model().histories.get(&chat).and_then(|h| h.msgs.first()).map(|m| m.id).ok_or("nothing is loaded yet")?,
            false => 0,
        };
        let request = tl::functions::messages::GetHistory {
            peer: peer.into(),
            offset_id,
            offset_date: 0,
            add_offset: 0,
            limit: PAGE,
            max_id: 0,
            min_id: 0,
            hash: 0,
        };
        use tl::enums::messages::Messages as M;
        let (messages, users, chats) = match patient(PATIENCE, link.client.invoke(&request)).await? {
            M::Messages(m) => (m.messages, m.users, m.chats),
            M::Slice(m) => (m.messages, m.users, m.chats),
            M::ChannelMessages(m) => (m.messages, m.users, m.chats),
            M::NotModified(_) => return Ok(String::new()),
        };
        self.learn(&link, &users, &chats).await;
        let more = messages.len() as i32 >= PAGE;
        let msgs = {
            let n = self.now();
            messages.iter().filter_map(|m| convert::message(m, &n.names)).map(|m| m.1).collect()
        };
        self.model().history(chat, msgs, older, more);
        Ok(String::new())
    }

    async fn send(&self, chat: i64, text: &str) -> Result<String, String> {
        let link = self.online()?;
        let peer = self.peer(&link, chat).await?;
        if text.trim().is_empty() {
            return Err("there is no text".into());
        }
        let sent = match timeout(PATIENCE, link.client.send_message(peer, InputMessage::new().text(text))).await {
            Ok(Ok(m)) => m,
            Ok(Err(InvocationError::Rpc(e))) => return Err(convert::error(&e.name, e.value)),
            // never again by itself: it could be there twice
            _ => return Err("perhaps not sent: look here again when there is a connection".into()),
        };
        let m = convert::message(&sent.raw, &self.now().names);
        if let Some((_, m, _)) = m {
            self.arrived(&link, chat, m, false).await;
        }
        Ok(String::new())
    }

    async fn act(&self, line: &str) -> Result<String, String> {
        let f: Vec<String> = line.split('\t').map(unescape).collect();
        let f: Vec<&str> = f.iter().map(String::as_str).collect();
        let chat = |s: &str| s.parse::<i64>().map_err(|_| "no such chat".to_string());
        match f[..] {
            ["app", id, hash] => {
                let id: i32 = id.trim().parse().ok().filter(|i| *i > 0).ok_or("the api_id is a number")?;
                let hash = hash.trim().to_lowercase();
                if hash.len() != 32 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("the api_hash has 32 characters, 0 to 9 and a to f".into());
                }
                self.keep(|c| c.api = Some((id, hash)))?;
                self.set("phone", "");
                self.wake.notify_one();
                Ok(String::new())
            }
            ["phone", n] => self.phone(&number(n).ok_or("the number needs its country's code, such as +491234567")?).await,
            ["code", c] => self.code(c).await,
            ["password", p] => self.password(p.into()).await,
            // another number, or another api_id
            ["back"] => {
                let state = self.now().state;
                match state {
                    "code" | "password" => self.set("phone", ""),
                    "phone" => self.set("app", ""),
                    _ => {}
                }
                Ok(String::new())
            }
            ["logout"] => {
                let link = self.online()?;
                patient(PATIENCE, async { link.client.sign_out().await }).await?;
                self.leave(&link);
                self.set("phone", "");
                link.handle.quit();
                Ok(String::new())
            }
            ["wake"] => {
                if self.now().state == "offline" {
                    self.wake.notify_one();
                }
                Ok(String::new())
            }
            ["open", c] => self.history(chat(c)?, false).await,
            ["older", c] => self.history(chat(c)?, true).await,
            ["read", c] => {
                let (link, c) = (self.online()?, chat(c)?);
                let peer = self.peer(&link, c).await?;
                self.model().read(c, 0);
                self.publish();
                patient(PATIENCE, link.client.mark_as_read(peer)).await.map(|_| String::new())
            }
            ["send", c, text] => self.send(chat(c)?, text).await,
            ["vibrate", v @ ("0" | "1")] => self.keep(|c| c.vibrate = v == "1").map(|_| String::new()),
            _ => Err("unknown request".into()),
        }
    }

    async fn serve(&self, mut c: UnixStream) {
        let (read, mut write) = c.split();
        let mut line = String::new();
        let mut read = BufReader::new(read.take(65536));
        match timeout(Duration::from_secs(5), read.read_line(&mut line)).await {
            Ok(Ok(_)) if line.ends_with('\n') => {}
            _ => return,
        }
        let answer = match self.act(line.trim_end_matches('\n')).await {
            Ok(s) => format!("ok {}\n", escape(&s)),
            Err(s) => format!("error {}\n", escape(&s)),
        };
        self.publish();
        let _ = write.write_all(answer.as_bytes()).await;
    }
}

pub fn run() -> io::Result<()> {
    let paths = Paths::new();
    if std::os::unix::net::UnixStream::connect(&paths.socket).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AddrInUse, "the service is running already"));
    }
    let _ = fs::remove_file(&paths.socket);
    // what a service before this one has left
    let _ = fs::remove_dir_all(&paths.chats);
    fs::create_dir_all(&paths.chats)?;
    fs::set_permissions(&paths.chats, fs::Permissions::from_mode(0o700))?;
    let conf = Conf::parse(&fs::read_to_string(paths.dir.join("conf")).unwrap_or_default());
    let service = Arc::new(Service::new(paths, conf));
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let listener = UnixListener::bind(&service.paths.socket)?;
        fs::set_permissions(&service.paths.socket, fs::Permissions::from_mode(0o600))?;
        let s = service.clone();
        let mut telegram = tokio::spawn(async move { s.telegram().await });
        loop {
            tokio::select! {
                c = listener.accept() => {
                    let (c, _) = c?;
                    let s = service.clone();
                    tokio::spawn(async move { s.serve(c).await });
                }
                // only with a panic: who started the service starts it again
                _ = &mut telegram => return Err(io::Error::other("the connection ended")),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(number("+49 (123) 456-78").as_deref(), Some("+4912345678"));
        assert_eq!(number("0049 12345678").as_deref(), Some("+4912345678"));
        for bad in ["", "0123 45678", "+49", "+49x2345678", "+12345678901234567"] {
            assert_eq!(number(bad), None, "{bad}");
        }
    }

    #[test]
    fn conf() {
        let c = Conf { api: Some((12, "ab".into())), vibrate: false };
        assert_eq!(Conf::parse(&c.text()), c);
        assert_eq!(Conf::parse(""), Conf { api: None, vibrate: true });
        assert_eq!(Conf::parse("api_id = 5\napi_hash = x\n").api, Some((5, "x".into())));
    }

    use crate::convert::tests::{person, plain, settings, user};
    use crate::store::tests::folder;
    use crate::store::{read_chats, read_history, Kind, State};

    /// What Telegram would send, without Telegram
    #[test]
    fn updates() {
        let dir = folder("updates");
        let paths = Paths {
            dir: dir.join("login"),
            chats: dir.clone(),
            socket: dir.join("sock"),
            status: dir.join("status"),
            server: None,
        };
        let s = Service::new(paths, Conf { api: Some((1, "x".into())), vibrate: false });
        let run = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        run.block_on(async {
            let session = Arc::new(FileSession::open(&dir.join("login/session"), None));
            // nobody runs it: a request would wait for ever
            let pool = SenderPool::with_configuration(session.clone(), 1, ConnectionParams::default());
            let link = Link { client: Client::new(pool.handle.clone()), handle: pool.handle.clone(), session };
            let mut ann = user(5, "Ann");
            ann.access_hash = Some(77);
            s.learn(&link, &[ann.into()], &[]).await;
            assert!(s.peer(&link, 5).await.is_ok() && s.peer(&link, 6).await.is_err());
            let chat = |id, title: &str, kind| Chat {
                id,
                kind,
                title: title.into(),
                unread: 0,
                muted: false,
                write: true,
                pinned: false,
                time: 1,
                out: false,
                text: String::new(),
                last: 1,
                read_out: 0,
            };
            let news: i64 = -1000000000009;
            s.model().put(chat(5, "Ann", Kind::User));
            s.model().put(chat(news, "News", Kind::Channel));
            s.model().history(5, Vec::new(), false, false);

            let new = |m: tl::types::Message| U::NewMessage(tl::types::UpdateNewMessage { message: m.into(), pts: 0, pts_count: 1 });
            s.update(&link, new(plain(person(5), 2, "Hello"))).await;
            let mut mine = plain(person(5), 3, "Hi Ann");
            mine.out = true;
            s.update(&link, new(mine)).await;
            let status = || fs::read_to_string(dir.join("status")).unwrap();
            let list = read_chats(&dir);
            assert_eq!((list[0].title.as_str(), list[0].text.as_str(), list[0].out), ("Ann", "Hi Ann", true));
            let states = || read_history(&dir, 5).unwrap().0.into_iter().map(|(m, s)| (m.id, s)).collect::<Vec<_>>();
            assert_eq!(states(), [(2, State::In), (3, State::Sent)]);

            s.update(&link, U::ReadHistoryOutbox(tl::types::UpdateReadHistoryOutbox { peer: person(5), max_id: 3, pts: 0, pts_count: 0 })).await;
            assert_eq!(states(), [(2, State::In), (3, State::Read)]);

            let post = |id, text| {
                let peer: tl::enums::Peer = tl::types::PeerChannel { channel_id: 9 }.into();
                U::NewChannelMessage(tl::types::UpdateNewChannelMessage { message: plain(peer, id, text).into(), pts: 0, pts_count: 1 })
            };
            s.update(&link, post(7, "one")).await;
            s.update(&link, post(8, "two")).await;
            assert!(status().contains("unread=3\n"), "{}", status());
            let muted = tl::types::UpdateNotifySettings {
                peer: tl::types::NotifyPeer { peer: tl::types::PeerChannel { channel_id: 9 }.into() }.into(),
                notify_settings: settings(Some(i32::MAX)),
            };
            s.update(&link, U::NotifySettings(muted)).await;
            assert!(status().contains("unread=1\n"), "{}", status());
            // read on another device
            let read = tl::types::UpdateReadHistoryInbox { folder_id: None, peer: person(5), top_msg_id: None, max_id: 3, still_unread_count: 0, pts: 0, pts_count: 0 };
            s.update(&link, U::ReadHistoryInbox(read)).await;
            assert!(status().contains("unread=0\n"), "{}", status());
            s.update(&link, U::DeleteMessages(tl::types::UpdateDeleteMessages { messages: vec![2], pts: 0, pts_count: 1 })).await;
            assert_eq!(states(), [(3, State::Read)]);

            // without a connection nothing is sent, and it says so
            s.now().link = Some(link.clone());
            s.set("offline", "no connection to Telegram");
            assert_eq!(s.act("send\t5\tHello").await, Err("no connection to Telegram".into()));
            assert_eq!(s.act("vibrate\t1").await, Ok(String::new()));
            assert_eq!(Conf::parse(&fs::read_to_string(dir.join("login/conf")).unwrap()), s.now().conf);
            s.leave(&link);
            s.publish();
            assert!(read_chats(&dir).is_empty() && read_history(&dir, 5).is_none());
        });
    }
}

//! Telegram's types in this program's own ones.

use crate::store::{Chat, Kind, Msg};
use grammers_session::types::{PeerId, PeerInfo};
use grammers_tl_types as tl;
use std::collections::HashMap;
use tl::enums::{DocumentAttribute as A, MessageAction as Act, MessageMedia as M};

/// How everybody and every chat is called
pub type Names = HashMap<i64, String>;

pub fn id(peer: &tl::enums::Peer) -> i64 {
    PeerId::from(peer).bot_api_dialog_id().unwrap_or(0)
}

fn chat_id(c: PeerInfo) -> i64 {
    c.id().bot_api_dialog_id().unwrap_or(0)
}

pub fn user_name(u: &tl::types::User) -> String {
    if u.deleted {
        return "Deleted account".into();
    }
    let name = [&u.first_name, &u.last_name].into_iter().flatten().map(|n| n.trim()).filter(|n| !n.is_empty()).collect::<Vec<_>>().join(" ");
    match (&u.username, &u.phone) {
        _ if !name.is_empty() => name,
        (Some(n), _) => format!("@{n}"),
        (_, Some(p)) => format!("+{p}"),
        _ => "Somebody".into(),
    }
}

pub fn learn(names: &mut Names, users: &[tl::enums::User], chats: &[tl::enums::Chat]) {
    for u in users {
        if let tl::enums::User::User(u) = u {
            names.insert(u.id, user_name(u));
        }
    }
    for c in chats {
        let (id, title) = match c {
            tl::enums::Chat::Chat(c) => (PeerInfo::from(c), &c.title),
            tl::enums::Chat::Forbidden(c) => (PeerInfo::from(c), &c.title),
            tl::enums::Chat::Channel(c) => (PeerInfo::from(c), &c.title),
            tl::enums::Chat::ChannelForbidden(c) => (PeerInfo::from(c), &c.title),
            _ => continue,
        };
        names.insert(chat_id(id), title.clone());
    }
}

fn seconds(s: i32) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

fn document(d: &tl::types::MessageMediaDocument) -> String {
    let Some(tl::enums::Document::Document(doc)) = &d.document else { return "File".into() };
    let find = |f: fn(&A) -> Option<String>| doc.attributes.iter().find_map(f);
    let name = find(|a| match a {
        A::Filename(f) => Some(f.file_name.clone()),
        _ => None,
    });
    find(|a| match a {
        A::Sticker(s) => Some(format!("Sticker {}", s.alt).trim().into()),
        A::Audio(a) if a.voice => Some(format!("Voice message {}", seconds(a.duration))),
        A::Audio(a) => {
            let title = [&a.performer, &a.title].into_iter().flatten().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" - ");
            Some(format!("Music {title} {}", seconds(a.duration)).replace("  ", " "))
        }
        A::Animated => Some("GIF".into()),
        _ => None,
    })
    .or_else(|| {
        find(|a| match a {
            A::Video(v) if v.round_message => Some(format!("Video message {}", seconds(v.duration as i32))),
            A::Video(v) => Some(format!("Video {}", seconds(v.duration as i32))),
            _ => None,
        })
    })
    .unwrap_or_else(|| match name {
        Some(n) => format!("File {n}, {} KB", doc.size / 1024 + 1),
        None => "File".into(),
    })
}

fn rich(t: &tl::enums::TextWithEntities) -> &str {
    let tl::enums::TextWithEntities::Entities(t) = t;
    &t.text
}

fn media(m: &M) -> Option<String> {
    Some(match m {
        // its address is in the text
        M::Empty | M::WebPage(_) => return None,
        M::Photo(_) => "Photo".into(),
        M::Document(d) => document(d),
        M::Geo(_) | M::GeoLive(_) => "Place".into(),
        M::Venue(v) => format!("Place: {}, {}", v.title, v.address),
        M::Contact(c) => format!("Contact: {} {} +{}", c.first_name, c.last_name, c.phone_number.trim_start_matches('+')).replace("  ", " "),
        M::Poll(p) => {
            let tl::enums::Poll::Poll(p) = &p.poll;
            let answers = p.answers.iter().filter_map(|a| match a {
                tl::enums::PollAnswer::Answer(a) => Some(format!("\n- {}", rich(&a.text))),
                _ => None,
            });
            format!("Poll: {}{}", rich(&p.question), answers.collect::<String>())
        }
        M::Dice(d) => format!("{} {}", d.emoticon, d.value),
        M::Story(_) => "Story".into(),
        M::Invoice(i) => format!("Invoice: {}", i.title),
        M::Game(_) => "Game".into(),
        _ => "Something this app cannot show".into(),
    })
}

fn action(a: &Act, names: &Names) -> String {
    let name = |id: &i64| names.get(id).map_or("somebody", |n| n.as_str()).to_string();
    let all = |ids: &[i64]| ids.iter().map(name).collect::<Vec<_>>().join(", ");
    match a {
        Act::PhoneCall(c) => {
            let what = if c.video { "Video call" } else { "Call" };
            match (&c.reason, c.duration) {
                (_, Some(d)) => format!("{what} {}", seconds(d)),
                (Some(tl::enums::PhoneCallDiscardReason::Missed), _) => format!("{what}, missed"),
                (Some(tl::enums::PhoneCallDiscardReason::Busy), _) => format!("{what}, declined"),
                _ => what.into(),
            }
        }
        Act::ChatCreate(c) => format!("created the group {}", c.title),
        Act::ChannelCreate(c) => format!("created {}", c.title),
        Act::ChatEditTitle(c) => format!("new name: {}", c.title),
        Act::ChatEditPhoto(_) => "new picture of the group".into(),
        Act::ChatAddUser(c) => format!("added: {}", all(&c.users)),
        Act::ChatDeleteUser(c) => format!("left: {}", name(&c.user_id)),
        Act::ChatJoinedByLink(_) | Act::ChatJoinedByRequest => "joined".into(),
        Act::PinMessage => "pinned a message".into(),
        Act::HistoryClear => "history cleared".into(),
        Act::ContactSignUp => "is on Telegram now".into(),
        Act::CustomAction(c) => c.message.clone(),
        Act::GroupCall(_) | Act::GroupCallScheduled(_) | Act::InviteToGroupCall(_) | Act::ConferenceCall(_) => "group call".into(),
        Act::SetMessagesTtl(_) => "changed when messages are deleted".into(),
        Act::TopicCreate(t) => format!("new topic: {}", t.title),
        _ => "did something this app cannot show".into(),
    }
}

/// What to show of a message: the chat, the message, and whether it came without a sound
pub fn message(m: &tl::enums::Message, names: &Names) -> Option<(i64, Msg, bool)> {
    let (chat, from_id, out, id_, date, text, silent) = match m {
        tl::enums::Message::Empty(_) => return None,
        tl::enums::Message::Service(m) => {
            (id(&m.peer_id), &m.from_id, m.out, m.id, m.date, format!("[{}]", action(&m.action, names)), m.silent)
        }
        tl::enums::Message::Message(m) => {
            let mut text = String::new();
            if let Some(tl::enums::MessageFwdHeader::Header(f)) = &m.fwd_from {
                let who = f.from_id.as_ref().and_then(|p| names.get(&id(p))).or(f.from_name.as_ref());
                text = who.map_or("Forwarded:\n".into(), |w| format!("From {w}:\n"));
            }
            let seen = m.media.as_ref().and_then(media);
            if let Some(s) = &seen {
                text += &format!("[{s}]");
                if !m.message.is_empty() {
                    text.push('\n');
                }
            }
            text += &m.message;
            if m.message.is_empty() && seen.is_none() {
                text += "[Something this app cannot show]";
            }
            (id(&m.peer_id), &m.from_id, m.out, m.id, m.date, text, m.silent)
        }
    };
    // in a chat of two it is clear
    let from = from_id.as_ref().filter(|_| chat < 0 && !out).map(id).filter(|f| *f != chat);
    let from = from.and_then(|f| names.get(&f).cloned()).unwrap_or_default();
    Some((chat, Msg { id: id_, out, time: date as i64, from, text }, silent))
}

/// Who may write there
fn allowed(b: &Option<tl::enums::ChatBannedRights>) -> bool {
    !matches!(b, Some(tl::enums::ChatBannedRights::Rights(b)) if b.view_messages || b.send_messages || b.send_plain)
}

fn kind_of(peer: i64, users: &[tl::enums::User], chats: &[tl::enums::Chat]) -> Option<(Kind, bool)> {
    let user = users.iter().find_map(|u| match u {
        tl::enums::User::User(u) if u.id == peer => Some((Kind::User, !u.deleted)),
        _ => None,
    });
    user.or_else(|| {
        chats.iter().find_map(|c| match c {
            tl::enums::Chat::Chat(c) if chat_id(PeerInfo::from(c)) == peer => {
                // a group that became a supergroup is in the list as that
                let free = c.creator || c.admin_rights.is_some() || allowed(&c.default_banned_rights);
                (!c.deactivated).then_some((Kind::Group, !c.left && free))
            }
            tl::enums::Chat::Forbidden(c) if chat_id(PeerInfo::from(c)) == peer => Some((Kind::Group, false)),
            tl::enums::Chat::Channel(c) if chat_id(PeerInfo::from(c)) == peer => {
                let admin = c.creator || matches!(&c.admin_rights, Some(tl::enums::ChatAdminRights::Rights(r)) if c.megagroup || r.post_messages);
                Some(if c.broadcast {
                    (Kind::Channel, admin)
                } else {
                    (Kind::Group, !c.left && (admin || allowed(&c.default_banned_rights) && allowed(&c.banned_rights)))
                })
            }
            tl::enums::Chat::ChannelForbidden(c) if chat_id(PeerInfo::from(c)) == peer => Some((Kind::Group, false)),
            _ => None,
        })
    })
}

/// Notifications that are off: for people, groups, channels, unless the chat says otherwise
pub type Defaults = [bool; 3];

pub fn muted(s: &tl::enums::PeerNotifySettings, now: i64) -> Option<bool> {
    let tl::enums::PeerNotifySettings::Settings(s) = s;
    match (s.mute_until, s.silent) {
        (Some(t), _) if t as i64 > now => Some(true),
        (_, Some(true)) => Some(true),
        (Some(_), _) | (_, Some(false)) => Some(false),
        _ => None,
    }
}

pub fn default_for(k: Kind, d: &Defaults) -> bool {
    d[match k {
        Kind::User => 0,
        Kind::Group => 1,
        Kind::Channel => 2,
    }]
}

/// The chats of a list from Telegram; also the channels' states, for their updates
#[allow(clippy::too_many_arguments)]
pub fn chats(
    dialogs: &[tl::enums::Dialog],
    messages: &[tl::enums::Message],
    users: &[tl::enums::User],
    groups: &[tl::enums::Chat],
    names: &Names,
    defaults: &Defaults,
    me: i64,
    now: i64,
) -> (Vec<Chat>, Vec<(i64, i32)>) {
    let mut states = Vec::new();
    let list = dialogs.iter().filter_map(|d| {
        let tl::enums::Dialog::Dialog(d) = d else { return None };
        let peer = id(&d.peer);
        if let (tl::enums::Peer::Channel(c), Some(pts)) = (&d.peer, d.pts) {
            states.push((c.channel_id, pts));
        }
        let (kind, write) = kind_of(peer, users, groups)?;
        let muted = muted(&d.notify_settings, now).unwrap_or(default_for(kind, defaults));
        // the archive is for what is out of the way, unless something new brings it back
        if d.folder_id == Some(1) && (muted || d.unread_count == 0) {
            return None;
        }
        let last = messages.iter().filter_map(|m| message(m, names)).find(|m| m.0 == peer && m.1.id == d.top_message).map(|m| m.1);
        Some(Chat {
            id: peer,
            kind,
            title: if peer == me { "Saved messages".into() } else { names.get(&peer)?.clone() },
            unread: d.unread_count,
            muted,
            write,
            pinned: d.pinned && d.folder_id != Some(1),
            time: last.as_ref().map_or(0, |m| m.time),
            out: last.as_ref().is_some_and(|m| m.out),
            text: last.map_or(String::new(), |m| m.text),
            last: d.top_message,
            read_out: d.read_outbox_max_id,
        })
    });
    let list = list.collect();
    (list, states)
}

/// For a person, what went wrong
pub fn error(name: &str, value: Option<u32>) -> String {
    match name {
        "API_ID_INVALID" | "CONNECTION_API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD" => "Telegram does not accept this api_id and api_hash",
        "PHONE_NUMBER_INVALID" => "this is not a phone number with its country's code",
        "PHONE_NUMBER_BANNED" => "Telegram has banned this number",
        "PHONE_NUMBER_FLOOD" | "PHONE_PASSWORD_FLOOD" => "tried too often: Telegram wants you to wait a day",
        "PHONE_CODE_INVALID" | "PHONE_CODE_EMPTY" => "the code is wrong",
        "PHONE_CODE_EXPIRED" => "the code is too old, ask for a new one",
        "PASSWORD_HASH_INVALID" => "the password is wrong",
        "FLOOD_WAIT" | "SLOWMODE_WAIT" => return format!("Telegram wants you to wait {} s", value.unwrap_or(0)),
        "CHAT_WRITE_FORBIDDEN" | "USER_BANNED_IN_CHANNEL" | "CHAT_ADMIN_REQUIRED" => "you may not write here",
        "PEER_FLOOD" => "Telegram limits this account: too many messages to strangers",
        "USER_IS_BLOCKED" | "YOU_BLOCKED_USER" => "blocked",
        "MESSAGE_TOO_LONG" => "the message is too long",
        "PHONE_NOT_OCCUPIED" | "USERNAME_NOT_OCCUPIED" | "USERNAME_INVALID" => "nobody found",
        n => return format!("Telegram says {n}"),
    }
    .into()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn user(id: i64, first: &str) -> tl::types::User {
        // all flags off: the rest is empty
        use tl::Deserializable;
        let mut b = Vec::new();
        b.extend(0u32.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(id.to_le_bytes());
        let mut u = tl::types::User::from_bytes(&b).unwrap();
        u.first_name = Some(first.into());
        u
    }

    pub fn settings(mute_until: Option<i32>) -> tl::enums::PeerNotifySettings {
        use tl::Deserializable;
        let mut s = tl::types::PeerNotifySettings::from_bytes(&0u32.to_le_bytes()).unwrap();
        s.mute_until = mute_until;
        s.into()
    }

    /// flags, flags2, id, peer, date, text
    pub fn plain(peer: tl::enums::Peer, id: i32, text: &str) -> tl::types::Message {
        use tl::{Deserializable, Serializable};
        let mut b = Vec::new();
        b.extend(0u32.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(id.to_le_bytes());
        b.extend(peer.to_bytes());
        b.extend(1000i32.to_le_bytes());
        b.extend(text.to_string().to_bytes());
        tl::types::Message::from_bytes(&b).unwrap()
    }

    pub fn person(user_id: i64) -> tl::enums::Peer {
        tl::types::PeerUser { user_id }.into()
    }

    #[test]
    fn names() {
        let mut u = user(5, "Ann");
        assert_eq!(user_name(&u), "Ann");
        u.last_name = Some("Lee".into());
        assert_eq!(user_name(&u), "Ann Lee");
        (u.first_name, u.last_name, u.username) = (None, None, Some("ann".into()));
        assert_eq!(user_name(&u), "@ann");
        u.deleted = true;
        assert_eq!(user_name(&u), "Deleted account");
    }

    #[test]
    fn texts() {
        let mut names = Names::new();
        learn(&mut names, &[user(5, "Ann").into(), user(6, "Bob").into()], &[]);
        let mut m = plain(person(5), 3, "Hello");
        m.from_id = Some(person(5));
        let (chat, msg, silent) = message(&m.clone().into(), &names).unwrap();
        assert_eq!((chat, msg.id, msg.text.as_str(), msg.from.as_str(), msg.time, silent), (5, 3, "Hello", "", 1000, false));
        // in a group with the writer's name, here with a photo
        let group: tl::enums::Peer = tl::types::PeerChat { chat_id: 9 }.into();
        let mut g = plain(group.clone(), 4, "look");
        g.from_id = Some(person(6));
        g.media = Some(tl::types::MessageMediaPhoto { spoiler: false, live_photo: false, photo: None, ttl_seconds: None, video: None }.into());
        let (chat, msg, _) = message(&g.clone().into(), &names).unwrap();
        assert_eq!((chat, msg.text.as_str(), msg.from.as_str()), (-9, "[Photo]\nlook", "Bob"));
        g.media = None;
        g.message.clear();
        assert_eq!(message(&g.into(), &names).unwrap().1.text, "[Something this app cannot show]");
        // a place for a place, and who is not known is nobody
        m.media = Some(tl::enums::MessageMedia::Geo(tl::types::MessageMediaGeo { geo: tl::enums::GeoPoint::Empty }));
        assert_eq!(message(&m.into(), &names).unwrap().1.text, "[Place]\nHello");
        assert_eq!(action(&tl::types::MessageActionChatDeleteUser { user_id: 77 }.into(), &names), "left: somebody");
        let call = tl::types::MessageActionPhoneCall { video: false, call_id: 1, reason: None, duration: Some(65) };
        assert_eq!(action(&call.into(), &names), "Call 1:05");
    }

    #[test]
    fn mute() {
        assert_eq!(muted(&settings(None), 100), None);
        assert_eq!(muted(&settings(Some(0)), 100), Some(false));
        assert_eq!(muted(&settings(Some(99)), 100), Some(false));
        assert_eq!(muted(&settings(Some(i32::MAX)), 100), Some(true));
    }

    #[test]
    fn lists() {
        let mut names = Names::new();
        let users: Vec<tl::enums::User> = vec![user(5, "Ann").into(), user(1, "Me").into()];
        learn(&mut names, &users, &[]);
        let dialog = |id: i64, unread: i32, folder: Option<i32>| -> tl::enums::Dialog {
            tl::types::Dialog {
                pinned: false,
                unread_mark: false,
                view_forum_as_messages: false,
                spam: false,
                peer: person(id),
                top_message: 3,
                read_inbox_max_id: 0,
                read_outbox_max_id: 2,
                unread_count: unread,
                unread_mentions_count: 0,
                unread_reactions_count: 0,
                unread_poll_votes_count: 0,
                notify_settings: settings(None),
                pts: None,
                draft: None,
                folder_id: folder,
                ttl_period: None,
            }
            .into()
        };
        let messages = vec![plain(person(5), 3, "Hello").into()];
        let get = |d: Vec<tl::enums::Dialog>, defaults| chats(&d, &messages, &users, &[], &names, &defaults, 1, 100).0;
        let c = get(vec![dialog(5, 2, None), dialog(1, 0, None), dialog(99, 0, None)], [false; 3]);
        assert_eq!(c.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Ann", "Saved messages"]);
        assert_eq!((c[0].unread, c[0].text.as_str(), c[0].time, c[0].muted, c[0].write), (2, "Hello", 1000, false, true));
        assert!(get(vec![dialog(5, 2, None)], [true, false, false])[0].muted);
        // archived: only with something new, and not if muted
        assert_eq!(get(vec![dialog(5, 0, Some(1))], [false; 3]).len(), 0);
        assert_eq!(get(vec![dialog(5, 1, Some(1))], [false; 3]).len(), 1);
        assert_eq!(get(vec![dialog(5, 1, Some(1))], [true; 3]).len(), 0);
    }
}

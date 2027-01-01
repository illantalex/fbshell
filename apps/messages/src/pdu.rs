//! SMS as the modem gives and takes them in PDU mode (3GPP TS 23.040, 23.038): numbers, times,
//! the GSM alphabet and UCS2, messages in several parts.

/// A part of a longer message: the sender's number for it, how many there are, which one (from 1)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub reference: u16,
    pub total: u8,
    pub seq: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sms {
    /// written on this side
    pub out: bool,
    pub number: String,
    /// when the service centre got it, seconds since 1970; only for received ones
    pub time: Option<i64>,
    pub part: Option<Part>,
    pub text: String,
}

/// The GSM alphabet; ESC stands at 0x1b
const GSM: [char; 128] = [
    '@', '£', '$', '¥', 'è', 'é', 'ù', 'ì', 'ò', 'Ç', '\n', 'Ø', 'ø', '\r', 'Å', 'å', //
    'Δ', '_', 'Φ', 'Γ', 'Λ', 'Ω', 'Π', 'Ψ', 'Σ', 'Θ', 'Ξ', '\u{1b}', 'Æ', 'æ', 'ß', 'É', //
    ' ', '!', '"', '#', '¤', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/', //
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?', //
    '¡', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', //
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'Ä', 'Ö', 'Ñ', 'Ü', '§', //
    '¿', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', //
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'ä', 'ö', 'ñ', 'ü', 'à',
];
/// After ESC
const EXTENSION: [(u8, char); 10] = [
    (0x0a, '\u{c}'),
    (0x14, '^'),
    (0x28, '{'),
    (0x29, '}'),
    (0x2f, '\\'),
    (0x3c, '['),
    (0x3d, '~'),
    (0x3e, ']'),
    (0x40, '|'),
    (0x65, '€'),
];
const ESC: u8 = 0x1b;

fn from_septets(septets: &[u8]) -> String {
    let mut s = String::new();
    let mut escaped = false;
    for &b in septets {
        if escaped {
            escaped = false;
            // an unknown one is shown as the character of the basic table
            s.push(EXTENSION.iter().find(|e| e.0 == b).map_or(GSM[b as usize], |e| e.1));
        } else if b == ESC {
            escaped = true;
        } else {
            s.push(GSM[b as usize]);
        }
    }
    s
}

/// One or two septets; None if the alphabet does not have the character
fn to_septets(c: char) -> Option<Vec<u8>> {
    if let Some(e) = EXTENSION.iter().find(|e| e.1 == c) {
        return Some(vec![ESC, e.0]);
    }
    GSM.iter().position(|&g| g == c && c != '\u{1b}').map(|i| vec![i as u8])
}

fn unpack(data: &[u8], count: usize) -> Vec<u8> {
    (0..count)
        .map_while(|i| {
            let (byte, bit) = (i * 7 / 8, i * 7 % 8);
            let low = *data.get(byte)? as u16;
            let high = data.get(byte + 1).copied().unwrap_or(0) as u16;
            Some(((low | high << 8) >> bit) as u8 & 0x7f)
        })
        .collect()
}

/// Septets behind `skip` bits that stay 0
fn pack(septets: &[u8], skip: usize) -> Vec<u8> {
    let mut v = vec![0u8; (skip + septets.len() * 7).div_ceil(8)];
    for (i, &s) in septets.iter().enumerate() {
        let at = skip + i * 7;
        let wide = (s as u16) << (at % 8);
        v[at / 8] |= wide as u8;
        if wide >> 8 != 0 {
            v[at / 8 + 1] |= (wide >> 8) as u8;
        }
    }
    v
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn to_hex(v: &[u8]) -> String {
    v.iter().map(|b| format!("{b:02X}")).collect()
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("the message is cut off".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn address(&mut self) -> Result<String, String> {
        let digits = self.byte()? as usize;
        let kind = self.byte()?;
        let data = self.take(digits.div_ceil(2))?;
        if kind & 0x70 == 0x50 {
            return Ok(from_septets(&unpack(data, digits * 4 / 7)));
        }
        let number = (0..digits).map(|i| {
            let nibble = if i % 2 == 0 { data[i / 2] & 15 } else { data[i / 2] >> 4 };
            b"0123456789*#abc?"[nibble as usize] as char
        });
        Ok(if kind & 0x70 == 0x10 { "+" } else { "" }.chars().chain(number).collect())
    }

    /// Year to second and the zone in quarters of an hour, each with its digits swapped
    fn time(&mut self) -> Result<Option<i64>, String> {
        let d = self.take(7)?;
        let two = |b: u8| ((b & 15) * 10 + (b >> 4)) as i64;
        let (y, m, day) = (2000 + two(d[0]), two(d[1]), two(d[2]));
        if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
            return Ok(None);
        }
        let zone = two(d[6] & !8) * if d[6] & 8 != 0 { -1 } else { 1 };
        Ok(Some(days(y, m, day) * 86400 + two(d[3]) * 3600 + two(d[4]) * 60 + two(d[5]) - zone * 900))
    }
}

/// Days from 1970-01-01 (Howard Hinnant's days_from_civil, for years after 0)
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y / 400, y % 400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

enum Coding {
    Gsm,
    Data,
    Ucs2,
}

fn coding(dcs: u8) -> Result<Coding, String> {
    Ok(match dcs >> 4 {
        0..=7 if dcs & 0x20 != 0 => return Err("a compressed message".into()),
        0..=7 => match dcs >> 2 & 3 {
            1 => Coding::Data,
            2 => Coding::Ucs2,
            _ => Coding::Gsm,
        },
        0xe => Coding::Ucs2,
        0xf if dcs & 4 != 0 => Coding::Data,
        _ => Coding::Gsm,
    })
}

/// The elements of a user data header that say which part this is
fn part(mut header: &[u8]) -> Option<Part> {
    while let [id, len, rest @ ..] = header {
        let data = rest.get(..*len as usize)?;
        let found = match (id, data) {
            (0, [r, total, seq]) => Some(Part { reference: *r as u16, total: *total, seq: *seq }),
            (8, [a, b, total, seq]) => Some(Part { reference: u16::from_be_bytes([*a, *b]), total: *total, seq: *seq }),
            _ => None,
        };
        if let Some(p) = found {
            return (p.total > 1 && (1..=p.total).contains(&p.seq)).then_some(p);
        }
        header = &rest[*len as usize..];
    }
    None
}

/// A message as +CMGL and +CMGR give it: the service centre's address and the message, in hex.
pub fn decode(hex: &str) -> Result<Sms, String> {
    let data = from_hex(hex.trim()).ok_or("not a message")?;
    let mut r = Reader(&data);
    let centre = r.byte()? as usize;
    r.take(centre)?;
    let first = r.byte()?;
    let out = match first & 3 {
        0 => false,
        1 => true,
        2 => return Err("a delivery report".into()),
        _ => return Err("an unknown kind of message".into()),
    };
    if out {
        r.byte()?; // the modem's number for it
    }
    let number = r.address()?;
    r.byte()?; // protocol
    let coding = coding(r.byte()?)?;
    let time = if out {
        // how long it is valid
        r.take([0, 7, 1, 7][(first >> 3 & 3) as usize])?;
        None
    } else {
        r.time()?
    };
    let len = r.byte()? as usize;
    let data = r.0;
    let header = if first & 0x40 != 0 { 1 + *data.first().ok_or("the message is cut off")? as usize } else { 0 };
    let part = part(data.get(1.min(header)..header).ok_or("the message is cut off")?);
    let text = match coding {
        Coding::Gsm => {
            let septets = unpack(data, len);
            if septets.len() < len {
                return Err("the message is cut off".into());
            }
            // the text starts at a septet's border
            from_septets(septets.get((header * 8).div_ceil(7)..).unwrap_or(&[]))
        }
        Coding::Ucs2 => {
            let body = data.get(header..len).ok_or("the message is cut off")?;
            let units: Vec<u16> = body.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        Coding::Data => format!("[{} bytes of data, not text]", len.saturating_sub(header)),
    };
    Ok(Sms { out, number, time, part, text })
}

/// What can be dialled: digits, * and #, with a + in front or not; spaces and the like are dropped
pub fn number(s: &str) -> Option<String> {
    let n: String = s.chars().filter(|c| !" -()/.".contains(*c)).collect();
    let digits = n.strip_prefix('+').unwrap_or(&n);
    let fine = (1..=20).contains(&digits.len()) && digits.chars().all(|c| c.is_ascii_digit() || (c == '*' || c == '#') && n == digits);
    fine.then_some(n)
}

fn address(number: &str) -> Vec<u8> {
    let (kind, digits) = match number.strip_prefix('+') {
        Some(d) => (0x91, d),
        None => (0x81, number),
    };
    let mut v = vec![digits.len() as u8, kind];
    let nibble = |b: u8| b"0123456789*#".iter().position(|&d| d == b).unwrap_or(0) as u8;
    for pair in digits.as_bytes().chunks(2) {
        v.push(nibble(pair[0]) | pair.get(1).map_or(0xf, |&b| nibble(b)) << 4);
    }
    v
}

/// The text cut into messages: septets, or UCS2 if the GSM alphabet lacks a character
enum Cut {
    Gsm(Vec<Vec<u8>>),
    Ucs2(Vec<Vec<u16>>),
}

/// Pieces that stay together (an escaped character, a surrogate pair), filled into parts
fn fill<T: Clone>(pieces: &[Vec<T>], single: usize, several: usize) -> Vec<Vec<T>> {
    if pieces.iter().map(Vec::len).sum::<usize>() <= single {
        return vec![pieces.concat()];
    }
    let mut parts = vec![Vec::new()];
    for p in pieces {
        if parts.last().unwrap().len() + p.len() > several {
            parts.push(Vec::new());
        }
        parts.last_mut().unwrap().extend_from_slice(p);
    }
    parts
}

fn cut(text: &str) -> Cut {
    match text.chars().map(to_septets).collect::<Option<Vec<_>>>() {
        Some(pieces) => Cut::Gsm(fill(&pieces, 160, 153)),
        None => {
            let pieces: Vec<Vec<u16>> = text.chars().map(|c| c.encode_utf16(&mut [0; 2]).to_vec()).collect();
            Cut::Ucs2(fill(&pieces, 70, 67))
        }
    }
}

/// How many messages a text takes, and how many more characters fit into the last one
pub fn size(text: &str) -> (usize, usize) {
    let (count, last, single, several) = match cut(text) {
        Cut::Gsm(p) => (p.len(), p.last().unwrap().len(), 160, 153),
        Cut::Ucs2(p) => (p.len(), p.last().unwrap().len(), 70, 67),
    };
    (count, if count == 1 { single } else { several } - last)
}

/// The messages for AT+CMGS: hex, and the length to announce (without the service centre's
/// address, which is the SIM's)
pub fn encode(number: &str, text: &str, reference: u8) -> Vec<(String, usize)> {
    let cut = cut(text);
    let total = match &cut {
        Cut::Gsm(p) => p.len(),
        Cut::Ucs2(p) => p.len(),
    };
    (0..total)
        .map(|i| {
            let header: &[u8] = if total > 1 { &[5, 0, 3, reference, total as u8, i as u8 + 1] } else { &[] };
            let mut v = vec![0, if total > 1 { 0x41 } else { 1 }, 0];
            v.extend(address(number));
            v.push(0);
            match &cut {
                Cut::Gsm(p) => {
                    let skip = (header.len() * 8).div_ceil(7);
                    v.extend([0, (skip + p[i].len()) as u8]);
                    let mut data = pack(&p[i], skip * 7);
                    data[..header.len()].copy_from_slice(header);
                    v.extend(data);
                }
                Cut::Ucs2(p) => {
                    v.extend([8, (header.len() + 2 * p[i].len()) as u8]);
                    v.extend(header);
                    v.extend(p[i].iter().flat_map(|u| u.to_be_bytes()));
                }
            }
            (to_hex(&v), v.len() - 1)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn received() {
        // the well-known example: +31641600986, "How are you?"
        let m = decode("07911326040000F0040B911346610089F60000208062917314080CC8F71D14969741F977FD07").unwrap();
        assert_eq!((m.out, m.number.as_str(), m.text.as_str()), (false, "+31641600986", "How are you?"));
        // 02-08-26 19:37:41, zone 08: minus 0
        assert_eq!(m.time, Some(1030390661));
        // the same with zone 80: 8 quarters of an hour, +2 h
        let m = decode("07911326040000F0040B911346610089F60000208062917314800CC8F71D14969741F977FD07").unwrap();
        assert_eq!(m.time, Some(1030390661 - 7200));
        assert_eq!(m.part, None);
    }

    #[test]
    fn senders() {
        // alphanumeric: "Info" packed is 49 B7 F9 0D: 4 septets = 28 bits = 7 half bytes
        let m = decode("000007D049B7F90D000042101010000000 01 31".replace(' ', "").as_str()).unwrap();
        assert_eq!((m.number.as_str(), m.text.as_str()), ("Info", "1"));
        // a short number, and a zone west of Greenwich: 24-01-01 00:00:00 -5 h (20 quarters: 02, sign 8)
        let m = decode("000005815155F5000842101000000 00A 04 0041 0431".replace(' ', "").as_str()).unwrap();
        assert_eq!((m.number.as_str(), m.text.as_str()), ("15555", "Aб"));
        assert_eq!(m.time, Some(1704067200 + 5 * 3600));
    }

    #[test]
    fn nonsense_is_refused() {
        for s in ["", "0", "zz", "07911326040000F0", "00", "0000", "00000BFF", "0002", "00400591215436F50000", "ёё"] {
            assert!(decode(s).is_err(), "{s}");
        }
        // every beginning of a good message, and every byte of it changed: no panic
        let good = &encode("+380441234567", &"Привіт ".repeat(30), 7)[1].0;
        let gsm = "07911326040000F0440B911346610089F60000208062917314080C050003AA0201C8F71D1496";
        for g in [good.as_str(), gsm] {
            (0..g.len()).filter(|i| g.is_char_boundary(*i)).for_each(|i| drop(decode(&g[..i])));
            for i in (0..g.len()).step_by(2) {
                for b in 0..=255u8 {
                    let _ = decode(&format!("{}{b:02X}{}", &g[..i], &g[i + 2..]));
                }
            }
        }
    }

    #[test]
    fn sent_example() {
        // 3GPP's classic: "hellohello" to +46708251358
        let v = encode("+46708251358", "hellohello", 0);
        assert_eq!(v, vec![("0001000B916407281553F80000 0AE8329BFD4697D9EC37".replace(' ', ""), 22)]);
    }

    #[test]
    fn there_and_back() {
        let long = "0123456789".repeat(40);
        let escaped = "a€".repeat(120);
        let smileys = "😀я".repeat(60);
        for text in ["", "x", "@£$ {[~]}\\^|€", "Hey, ÄÖÜß à è", "Привіт, як справи? Їжак ґ", "“quotes” – 😀", "1234567", "12345678", &long, &escaped, &smileys] {
            for number in ["+380441234567", "15555", "+4912345678", "*100#"] {
                let parts = encode(number, text, 200);
                assert_eq!(size(text).0, parts.len());
                let mut all = String::new();
                for (i, (hex, len)) in parts.iter().enumerate() {
                    assert_eq!(hex.len() / 2 - 1, *len);
                    assert!(*len <= 164, "{len}");
                    let m = decode(hex).unwrap();
                    assert_eq!((m.out, m.number.as_str(), m.time), (true, number, None));
                    let want = Part { reference: 200, total: parts.len() as u8, seq: i as u8 + 1 };
                    assert_eq!(m.part, (parts.len() > 1).then_some(want));
                    all += &m.text;
                }
                assert_eq!(all, *text);
            }
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(size(""), (1, 160));
        assert_eq!(size(&"a".repeat(160)), (1, 0));
        assert_eq!(size(&"a".repeat(161)), (2, 306 - 161));
        assert_eq!(size("€"), (1, 158));
        assert_eq!(size(&"я".repeat(70)), (1, 0));
        assert_eq!(size(&"я".repeat(71)), (2, 134 - 71));
        // an escaped character is not cut in two: 152 + 2 do not fit into 153
        assert_eq!(size(&format!("{}€{}", "a".repeat(152), "a".repeat(20))), (2, 153 - 22));
    }

    #[test]
    fn numbers() {
        assert_eq!(number("+38 (044) 123-45-67").as_deref(), Some("+380441234567"));
        assert_eq!(number("15555").as_deref(), Some("15555"));
        for bad in ["", "+", "Info", "+1*2", "1+2", "123456789012345678901"] {
            assert_eq!(number(bad), None, "{bad}");
        }
    }
}

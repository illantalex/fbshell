//! Texts for the display's cells, and for the lines that an app and its service exchange.

/// Emoji that have a well-known form in letters; others are shown as a box
const SMILEYS: &[(&str, &str)] = &[
    ("😀😃😄😊🙂☺", ":)"),
    ("😁😆😂🤣😅", ":D"),
    ("😉😜", ";)"),
    ("😛😝😋", ":P"),
    ("🙁☹😞😔😟😕", ":("),
    ("😢😭😥", ":'("),
    ("😮😲😯😱", ":O"),
    ("😘😗😙😚", ":*"),
    ("😍🥰", "<3)"),
    ("❤♥💙💛💚💜🧡💕💖", "<3"),
    ("👍", "(+)"),
    ("👎", "(-)"),
];

/// One cell for each character, in the letters that fbshell has
pub fn plain(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' | '\u{a0}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{3000}' => out.push(' '),
            '…' => out.push_str("..."),
            // parts of other characters: directions, joiners, accents, skin colours
            '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' => {}
            '\u{300}'..='\u{36f}' | '\u{feff}' | '\u{1f3fb}'..='\u{1f3ff}' => {}
            c if c.is_control() => {}
            c => match SMILEYS.iter().find(|s| s.0.contains(c)) {
                Some(s) => out.push_str(s.1),
                // arrows and signs to the end of the pictures, and the scripts two cells wide
                None if c >= '\u{1100}' || ('\u{2190}'..='\u{2bff}').contains(&c) => out.push('?'),
                None => out.push(c),
            },
        }
    }
    out
}

/// Lines of at most `width` characters, broken at spaces where there are any
pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in s.split('\n') {
        let mut line = String::new();
        let mut len = 0;
        for word in paragraph.split(' ') {
            let mut word: Vec<char> = word.chars().collect();
            if len > 0 && len + 1 + word.len() > width {
                lines.push(std::mem::take(&mut line));
                len = 0;
            } else if len > 0 {
                line.push(' ');
                len += 1;
            }
            while word.len() > width {
                lines.push(word.drain(..width).collect());
            }
            len += word.len();
            line.extend(word);
        }
        lines.push(line);
    }
    lines
}

fn local(t: i64) -> libc::tm {
    unsafe {
        let t = t as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    }
}

/// The time today, otherwise the day, with the year if that is not clear
pub fn when(t: i64) -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) } as i64;
    let recent = (now - t).abs() < 180 * 86400;
    let (tm, now) = (local(t), local(now));
    let time = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
    let day = format!("{:02}.{:02}.", tm.tm_mday, tm.tm_mon + 1);
    if recent && tm.tm_yday == now.tm_yday {
        time
    } else if recent {
        format!("{day} {time}")
    } else {
        format!("{day}{} {time}", tm.tm_year + 1900)
    }
}

/// Tabs separate the fields of a line, and line ends the lines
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells() {
        assert_eq!(plain("Так 👍🏽 ❤️\u{200d}…\tї"), "Так (+) <3... ї");
        assert_eq!(plain("東🎉→\r\n"), "???\n");
    }

    #[test]
    fn lines() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("a\n\nb", 7), ["a", "", "b"]);
        assert_eq!(wrap("https://example.org x", 8), ["https://", "example.", "org x"]);
        assert_eq!(wrap("", 7), [""]);
        for w in 1..20 {
            assert!(wrap("Дуже довге слово: Донаудампфшифф  two", w).iter().all(|l| l.chars().count() <= w));
        }
    }
}

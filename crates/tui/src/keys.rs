//! The terminal's bytes as keys. A terminal sends a key as one byte, as
//! UTF-8, or as an escape sequence.

/// A key the reader pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Enter,
    Esc,
    Tab,
    BackTab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

/// The bytes not yet a whole key.
#[derive(Debug, Default)]
pub struct Keys {
    pending: Vec<u8>,
}

/// The key of a whole escape sequence `ESC [ body` (or `ESC O body`).
fn sequence(body: &str) -> Option<Key> {
    Some(match body {
        "A" => Key::Up,
        "B" => Key::Down,
        "C" => Key::Right,
        "D" => Key::Left,
        "H" | "1~" | "7~" => Key::Home,
        "F" | "4~" | "8~" => Key::End,
        "5~" => Key::PageUp,
        "6~" => Key::PageDown,
        "Z" => Key::BackTab,
        _ => return None,
    })
}

fn plain(c: char) -> Key {
    match c {
        '\r' => Key::Enter,
        '\t' => Key::Tab,
        '\u{7f}' | '\u{8}' => Key::Backspace,
        c if u32::from(c) < 27 => Key::Ctrl(char::from_u32(u32::from(c) + 96).unwrap_or('?')),
        c => Key::Char(c),
    }
}

impl Keys {
    /// The keys of `bytes` after those held back. No bytes means the
    /// terminal sent nothing for a while: an escape held back is the Esc key.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Key> {
        let idle = bytes.is_empty();
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut at = 0;
        while at < self.pending.len() {
            let rest = &self.pending[at..];
            let used =
                if rest[0] == 0x1b { escape(rest, idle, &mut out) } else { text(rest, &mut out) };
            if used == 0 {
                break;
            }
            at += used;
        }
        self.pending.drain(..at);
        out
    }
}

/// Reads one escape sequence; the bytes used, 0 if it is not whole yet.
fn escape(rest: &[u8], idle: bool, out: &mut Vec<Key>) -> usize {
    let Some(second) = rest.get(1) else {
        if idle {
            out.push(Key::Esc);
            return 1;
        }
        return 0;
    };
    if *second != b'[' && *second != b'O' {
        out.push(Key::Esc);
        return 1;
    }
    let Some(end) = rest[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
        return if idle { rest.len() } else { 0 };
    };
    let body = String::from_utf8_lossy(&rest[2..=2 + end]);
    out.extend(sequence(&body));
    end + 3
}

/// Reads one character; the bytes used, 0 if its UTF-8 is not whole yet.
fn text(rest: &[u8], out: &mut Vec<Key>) -> usize {
    let len = match rest[0] {
        b if b < 0x80 => 1,
        b if b >> 5 == 0b110 => 2,
        b if b >> 4 == 0b1110 => 3,
        b if b >> 3 == 0b11110 => 4,
        _ => {
            return 1;
        }
    };
    if rest.len() < len {
        return 0;
    }
    if let Some(c) = std::str::from_utf8(&rest[..len]).ok().and_then(|s| s.chars().next()) {
        out.push(plain(c));
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_become_keys() {
        let keys = |bytes: &[u8]| Keys::default().feed(bytes);
        assert_eq!(
            keys(b"j\r\t\x7f\x03"),
            [Key::Char('j'), Key::Enter, Key::Tab, Key::Backspace, Key::Ctrl('c')]
        );
        assert_eq!(
            keys(b"\x1b[A\x1b[6~\x1b[Z\x1bOH"),
            [Key::Up, Key::PageDown, Key::BackTab, Key::Home]
        );
        assert_eq!(
            keys(b"\x1b[D\x1b[C\x1b[5~\x1b[F"),
            [Key::Left, Key::Right, Key::PageUp, Key::End]
        );
        assert_eq!(keys(b"\n\x0b"), [Key::Ctrl('j'), Key::Ctrl('k')]);
        assert_eq!(keys("é€😀".as_bytes()), [Key::Char('é'), Key::Char('€'), Key::Char('😀')]);
        assert_eq!(keys(b"\x1b[99x\xffq"), [Key::Char('q')]);
    }

    #[test]
    fn a_sequence_in_two_reads_is_one_key_and_a_lone_escape_is_esc() {
        let mut keys = Keys::default();
        assert_eq!(keys.feed(b"\x1b"), []);
        assert_eq!(keys.feed(b"[B"), [Key::Down]);
        assert_eq!(keys.feed(b"\x1b"), []);
        assert_eq!(keys.feed(b""), [Key::Esc]);
        assert_eq!(keys.feed(&"é".as_bytes()[..1]), []);
        assert_eq!(keys.feed(&"é".as_bytes()[1..]), [Key::Char('é')]);
        assert_eq!(keys.feed(b"\x1bx"), [Key::Esc, Key::Char('x')]);
        assert_eq!(keys.feed(b"\x1b[1"), []);
        assert_eq!(keys.feed(b""), []);
        assert_eq!(keys.feed(b"k"), [Key::Char('k')]);
    }
}

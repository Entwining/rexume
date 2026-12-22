/// The line a person types, from the bytes a terminal in raw mode sends. The keys are the ones a
/// terminal's own line input has; an arrow or function key does nothing.
#[derive(Default)]
pub struct Editor {
    line: String,
    pending: Vec<u8>,
    pasting: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Typed {
    Prompt(String),
    Quit,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const ESCAPE: u8 = 0x1b;

impl Editor {
    pub fn line(&self) -> &str {
        &self.line
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Typed> {
        // The Escape key was pressed alone, and no paste begins.
        if self.pending == [ESCAPE] && !self.pasting && !bytes.starts_with(b"[") {
            self.pending.clear();
        }
        self.pending.extend_from_slice(bytes);
        let mut typed = Vec::new();
        let mut at = 0;
        while let Some((key, length)) = next(&self.pending[at..], self.pasting) {
            at += length;
            match key {
                Key::PasteStart => self.pasting = true,
                Key::PasteEnd => self.pasting = false,
                Key::Char('\n') if !self.pasting => {
                    let line = std::mem::take(&mut self.line);
                    if !line.trim().is_empty() {
                        typed.push(Typed::Prompt(line));
                    }
                }
                Key::Char(c) if !c.is_control() || (self.pasting && matches!(c, '\n' | '\t')) => {
                    self.line.push(c);
                }
                Key::Char(c) if !self.pasting => typed.extend(self.control(c)),
                Key::Char(_) | Key::Ignored => {}
            }
        }
        self.pending.drain(..at);
        typed
    }

    fn control(&mut self, key: char) -> Option<Typed> {
        match key {
            // Backspace, which some terminals send as Ctrl-H.
            '\x7f' | '\x08' => {
                self.line.pop();
            }
            // Ctrl-C and Ctrl-D.
            '\x03' | '\x04' if self.line.is_empty() => return Some(Typed::Quit),
            // Ctrl-C and Ctrl-U.
            '\x03' | '\x15' => self.line.clear(),
            // Ctrl-W.
            '\x17' => {
                let kept = self.line.trim_end();
                let end = kept.rfind(char::is_whitespace).map_or(0, |at| {
                    at + kept[at..].chars().next().map_or(0, char::len_utf8)
                });
                self.line.truncate(end);
            }
            _ => {}
        }
        None
    }
}

enum Key {
    Char(char),
    PasteStart,
    PasteEnd,
    Ignored,
}

/// The first key in `bytes` and its length; `None` when the rest of it has not arrived, such as that
/// of a paste's marker after an escape.
fn next(bytes: &[u8], pasting: bool) -> Option<(Key, usize)> {
    match bytes {
        [] | [ESCAPE] => None,
        [ESCAPE, ..] if pasting => {
            if bytes.starts_with(PASTE_END) {
                Some((Key::PasteEnd, PASTE_END.len()))
            } else if PASTE_END.starts_with(bytes) {
                None
            } else {
                Some((Key::Ignored, 1))
            }
        }
        [ESCAPE, b'[', rest @ ..] => {
            let length = 2 + rest.iter().position(|b| (0x40..=0x7e).contains(b))? + 1;
            let key = if &bytes[..length] == PASTE_START {
                Key::PasteStart
            } else {
                Key::Ignored
            };
            Some((key, length))
        }
        [ESCAPE, b'O', ..] => (bytes.len() > 2).then_some((Key::Ignored, 3)),
        [ESCAPE, ..] => Some((Key::Ignored, 2)),
        [first, ..] => {
            let length = match first {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => 1,
            };
            let char = std::str::from_utf8(bytes.get(..length)?).ok();
            match char.and_then(|text| text.chars().next()) {
                Some(char) => Some((Key::Char(char), length)),
                None => Some((Key::Ignored, 1)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str) -> Typed {
        Typed::Prompt(text.to_owned())
    }

    #[test]
    fn keys_edit_the_line_and_enter_sends_it() {
        for (keys, typed, line) in [
            ("fix it\n", vec![prompt("fix it")], ""),
            ("\n  \nab", vec![], "ab"),
            ("caf\u{e9}\u{4e2d}\x7f\x7f", vec![], "caf"),
            ("one two \x17three", vec![], "one three"),
            ("one\x17\x15two", vec![], "two"),
            ("one\x03", vec![], ""),
            ("one\x04", vec![], "one"),
            ("\x03", vec![Typed::Quit], ""),
            ("\x04", vec![Typed::Quit], ""),
            ("a\x1b[D\x1b[1;5C\x1bOP\x1b", vec![], "a"),
            (
                "\x1b[200~one\n\ttwo\x1b[31m\x03\x1b[201~!\n",
                vec![prompt("one\n\ttwo[31m!")],
                "",
            ),
        ] {
            let mut editor = Editor::default();
            assert_eq!(editor.feed(keys.as_bytes()), typed, "{keys:?}");
            assert_eq!(editor.line(), line, "{keys:?}");
        }
    }

    #[test]
    fn a_key_may_arrive_in_parts() {
        let mut editor = Editor::default();
        editor.feed(b"\x1b[200~");
        for byte in "\u{4e2d}\nb\x1b[201~\n".bytes().take(11) {
            assert_eq!(editor.feed(&[byte]), []);
        }
        assert_eq!(editor.feed(b"\n"), [prompt("\u{4e2d}\nb")]);
    }

    #[test]
    fn a_pastes_start_may_arrive_in_parts_and_a_lone_escape_is_the_key() {
        for at in 1..PASTE_START.len() {
            let mut editor = Editor::default();
            assert_eq!(editor.feed(&PASTE_START[..at]), []);
            assert_eq!(editor.feed(&PASTE_START[at..]), []);
            assert_eq!(editor.feed(b"one\ntwo\x1b[201~"), [], "{at}");
            assert_eq!(editor.line(), "one\ntwo", "{at}");
        }
        let mut editor = Editor::default();
        editor.feed(b"\x1b");
        assert_eq!(editor.feed(b"go\n"), [prompt("go")]);
    }
}

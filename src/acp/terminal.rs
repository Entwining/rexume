use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use anyhow::{Context, Result};
use rustix::termios::{
    InputModes, LocalModes, OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcgetwinsize,
    tcsetattr,
};
use unicode_width::UnicodeWidthChar as _;

use super::editor::{Editor, Typed};

const BRACKETED_PASTE_ON: &str = "\x1b[?2004h";
const BRACKETED_PASTE_OFF: &str = "\x1b[?2004l";
/// Back to the start of the typed line, which stays on one row, and clear what follows.
const CLEAR_LINE: &str = "\r\x1b[J";
const PROMPT: &str = "> ";
const QUOTE: &str = "| ";

#[derive(Clone, Copy)]
pub enum Style {
    Plain,
    Bold,
    Dim,
}

/// The pane as a transcript with the line the person types below it. Everything printed goes
/// through `printable`, so that text of the agent's never acts on the terminal. A failed write is
/// no error: the terminal is gone then, which its input tells the host.
pub struct Terminal {
    input: File,
    output: File,
    before: Termios,
    editor: Editor,
    /// The agent's words after the last line's end: output comes in whole lines, above the typed
    /// one.
    unfinished: String,
}

pub enum Read {
    Typed(Vec<Typed>),
    HungUp,
}

impl Terminal {
    pub fn open(input: OwnedFd, output: OwnedFd) -> Result<Self> {
        let before = tcgetattr(&input).context("failed to read the terminal's settings")?;
        let mut raw = before.clone();
        // Signals from keys and flow control would leave the host without the key; output
        // processing and the conversion of Enter to a newline stay on.
        raw.local_modes
            .remove(LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG | LocalModes::IEXTEN);
        raw.input_modes.remove(InputModes::IXON);
        raw.special_codes[SpecialCodeIndex::VMIN] = 1;
        raw.special_codes[SpecialCodeIndex::VTIME] = 0;
        tcsetattr(&input, OptionalActions::Now, &raw).context("failed to set the terminal up")?;
        let mut terminal = Self {
            input: input.into(),
            output: output.into(),
            before,
            editor: Editor::default(),
            unfinished: String::new(),
        };
        terminal.write(&format!("{BRACKETED_PASTE_ON}{PROMPT}"));
        Ok(terminal)
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.input.as_fd()
    }

    /// The descriptor is shared with the program that started the host, so it stays blocking; a
    /// read after the queue reported it returns at once.
    pub fn read(&mut self) -> Read {
        let mut keys = [0; 4096];
        match self.input.read(&mut keys) {
            Ok(n) if n > 0 => {
                let typed = self.editor.feed(&keys[..n]);
                self.write(&format!("{CLEAR_LINE}{}", self.typed_line()));
                Read::Typed(typed)
            }
            _ => Read::HungUp,
        }
    }

    /// Lets the person choose one of a request's `options`, or none any more.
    pub fn offer(&mut self, options: usize) {
        self.editor.offer(options);
        self.write(&format!("{CLEAR_LINE}{}", self.typed_line()));
    }

    pub fn print(&mut self, style: Style, text: &str) {
        let (on, off) = match style {
            Style::Plain => ("", ""),
            Style::Bold => ("\x1b[1m", "\x1b[0m"),
            Style::Dim => ("\x1b[2m", "\x1b[0m"),
        };
        self.write(&format!(
            "{CLEAR_LINE}{on}{}{off}\n{}",
            printable(text),
            self.typed_line()
        ));
    }

    pub fn stream(&mut self, text: &str) {
        self.unfinished.push_str(text);
        if let Some(end) = text.rfind('\n') {
            let rest = self
                .unfinished
                .split_off(self.unfinished.len() - text.len() + end + 1);
            let lines = std::mem::replace(&mut self.unfinished, rest);
            self.print(Style::Plain, lines.strip_suffix('\n').unwrap_or(&lines));
        }
    }

    pub fn end_stream(&mut self) {
        let rest = std::mem::take(&mut self.unfinished);
        if !rest.is_empty() {
            self.print(Style::Plain, &rest);
        }
    }

    /// Prints `text` on one row, and returns whether that shows all of it.
    pub fn row(&mut self, style: Style, text: &str) -> bool {
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let row = fitting(&words, self.columns());
        self.print(style, row);
        row == text
    }

    /// Prints the agent's `text` with a mark before each row, so that none looks like the host's.
    pub fn quote(&mut self, text: &str) {
        // A wide character needs two columns.
        let room = self.columns().saturating_sub(QUOTE.len()).max(2);
        let text = printable(text).replace('\t', "    ");
        let mut rows = Vec::new();
        for mut line in text.split('\n') {
            loop {
                let (row, rest) = line.split_at(fitting(line, room).len());
                rows.push(format!("{QUOTE}{row}"));
                if rest.is_empty() {
                    break;
                }
                line = rest;
            }
        }
        self.print(Style::Plain, &rows.join("\n"));
    }

    /// Reports what the pane's program is doing with Rex's Program Status sequence (OSC 7501).
    pub fn status(&mut self, state: &str) {
        self.write(&format!("\x1b]7501;state={state}:app=rexume-acp\x1b\\"));
    }

    fn columns(&self) -> usize {
        tcgetwinsize(&self.output)
            .ok()
            .map(|size| usize::from(size.ws_col))
            .filter(|&columns| columns > 0)
            .unwrap_or(80)
    }

    /// The end of the typed line, as much as fits on one row.
    fn typed_line(&self) -> String {
        if self.editor.choosing() {
            return "Option: ".to_owned();
        }
        let mut room = self.columns().saturating_sub(PROMPT.len() + 1);
        let line = self.editor.line();
        let mut start = line.len();
        for (at, c) in line.char_indices().rev() {
            let width = c.width().unwrap_or(1);
            if width > room {
                break;
            }
            room -= width;
            start = at;
        }
        let mut row = PROMPT.to_owned();
        for c in line[start..].chars() {
            // A pasted line's end or tab takes one column.
            row.push(match c {
                '\n' => '\u{23ce}',
                c if c.is_control() => ' ',
                c => c,
            });
        }
        row
    }

    fn write(&mut self, text: &str) {
        let _ = self.output.write_all(text.as_bytes());
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // First, since a write waits while nothing reads the terminal.
        let _ = tcsetattr(&self.input, OptionalActions::Now, &self.before);
        self.write(&format!("{CLEAR_LINE}{BRACKETED_PASTE_OFF}"));
    }
}

/// The start of `text` that takes at most `room` columns.
fn fitting(text: &str, mut room: usize) -> &str {
    let end = text.char_indices().find_map(|(at, c)| {
        let width = c.width().unwrap_or(0);
        if width > room {
            return Some(at);
        }
        room -= width;
        None
    });
    &text[..end.unwrap_or(text.len())]
}

/// Without the characters a terminal acts on, escape sequences' first ones among them.
pub fn printable(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

#[cfg(test)]
mod tests;

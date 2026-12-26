use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{Conversation, Sealed, Span, Turn, content_texts, inbox, text_at};

pub const EXTENSION: &str = concat!(
    include_str!("pi/extension.ts"),
    include_str!("inbox.ts"),
    include_str!("control.ts")
);

const NOTICE: &str = "rexume";

pub fn records(state_dir: &Path) -> PathBuf {
    state_dir.join("pi")
}

/// The extension appends a line for each signal or lost terminal that ended an interactive Pi in a
/// Rex pane, since Pi reports that end to extensions as a quit.
pub fn exits(state_dir: &Path, native_id: &str) -> PathBuf {
    records(state_dir).join(format!("{}.jsonl", native_id.replace('/', "_")))
}

/// Every released extension watches this path, and a running Pi keeps the extension it loaded.
pub fn inbox(state_dir: &Path, native_id: &str) -> PathBuf {
    inbox::dir(&state_dir.join("inbox"), native_id)
}

/// The flags Pi keeps in the resume command it reports to a terminal (`RESUME_FLAGS` in its
/// `cli/args.js`), each with whether it takes a value: without them a reopened session would have
/// other tools, resources, or instructions than the one that ran, possibly more access.
const LAUNCH_FLAGS: &[(&str, bool)] = &[
    ("--tools", true),
    ("-t", true),
    ("--exclude-tools", true),
    ("-xt", true),
    ("--no-tools", false),
    ("-nt", false),
    ("--no-builtin-tools", false),
    ("-nbt", false),
    ("--extension", true),
    ("-e", true),
    ("--no-extensions", false),
    ("-ne", false),
    ("--no-mcp", false),
    ("--skill", true),
    ("--no-skills", false),
    ("-ns", false),
    ("--prompt-template", true),
    ("--no-prompt-templates", false),
    ("-np", false),
    ("--theme", true),
    ("--no-themes", false),
    ("--no-context-files", false),
    ("-nc", false),
    ("--system-prompt", true),
    ("--append-system-prompt", true),
    ("--approve", false),
    ("-a", false),
    ("--no-approve", false),
    ("-na", false),
    ("--models", true),
];

/// Pi's parser takes a flag's value from the next argument whatever it looks like, and reads
/// nothing after `--` as a flag.
pub fn launch_flags(args: &[&str]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = args.iter().take_while(|arg| **arg != "--");
    while let Some(arg) = args.next() {
        match LAUNCH_FLAGS.iter().find(|(flag, _)| flag == arg) {
            Some((_, false)) => kept.push((*arg).to_owned()),
            Some((_, true)) => {
                if let Some(value) = args.next() {
                    kept.extend([(*arg).to_owned(), (*value).to_owned()]);
                }
            }
            None => {}
        }
    }
    kept
}

pub fn resume_argv(c: &Conversation) -> Vec<String> {
    let mut argv = vec![
        "pi".to_owned(),
        "--session".to_owned(),
        c.transcript.clone().unwrap_or_else(|| c.native_id.clone()),
    ];
    argv.extend(c.setting_strings("launch_flags").map(str::to_owned));
    if let (Some(provider), Some(model)) = (c.setting("provider"), c.setting("model")) {
        argv.extend([
            "--provider".to_owned(),
            provider.to_owned(),
            "--model".to_owned(),
            model.to_owned(),
        ]);
    }
    if let Some(effort) = c.setting("effort") {
        argv.extend(["--thinking".to_owned(), effort.to_owned()]);
    }
    argv
}

/// Pi restores the current branch's model and thinking level itself once the session has messages,
/// which is when it writes its file, and a setting given on the command line would override them.
pub fn settings(transcript: &Path, conversation: &mut Conversation) {
    if transcript.exists() {
        for key in ["provider", "model", "effort"] {
            conversation.settings.remove(key);
        }
    }
}

pub fn received(record: &Value) -> bool {
    record.get("type").and_then(Value::as_str) == Some("custom_message")
        && record.get("customType").and_then(Value::as_str) == Some(NOTICE)
}

#[derive(Default)]
pub struct Parser {
    turn: Option<Turn>,
    open: Option<u64>,
    /// The extension marked the assistant message that follows as an error Pi has not settled.
    marked: bool,
    /// The text of a marked error: the turn stays open, since Pi may still retry or compact.
    unsettled: Option<String>,
}

impl Parser {
    pub fn feed(&mut self, record: &Value, span: Span, sealed: &mut Vec<Sealed>) {
        let message = match record.get("type").and_then(Value::as_str) {
            Some("message") => record.get("message"),
            Some("custom_message") if received(record) => {
                if self.open.is_none() || record["details"] != "steer" {
                    self.start(record, span);
                }
                return;
            }
            Some("custom") => return self.marker(record, span, sealed),
            _ => return,
        };
        let Some(message) = message else {
            return;
        };
        let ended = match message.get("role").and_then(Value::as_str) {
            Some("user") => return self.start(record, span),
            Some("assistant") => {
                let marked = std::mem::take(&mut self.marked);
                self.unsettled = None;
                match message.get("stopReason").and_then(Value::as_str) {
                    Some("stop") => Turn::Completed {
                        reference: text_at(record, "/id"),
                        text: content_texts(message.get("content")).join("\n"),
                    },
                    Some("aborted") => Turn::Cancelled,
                    Some("error") if marked => {
                        self.unsettled = Some(text_at(message, "/errorMessage"));
                        return self.go_on(span);
                    }
                    Some("error") => Turn::Failed {
                        text: text_at(message, "/errorMessage"),
                    },
                    _ => return self.go_on(span),
                }
            }
            _ => return,
        };
        self.seal(ended, span, sealed);
    }

    /// The extension's markers around an error, which `pi::EXTENSION` writes as custom entries.
    fn marker(&mut self, record: &Value, span: Span, sealed: &mut Vec<Sealed>) {
        match record.get("customType").and_then(Value::as_str) {
            Some("rexume-unsettled") => self.marked = true,
            Some("rexume-settled") => {
                let Some(text) = self.unsettled.take() else {
                    return;
                };
                let aborted = record.pointer("/data/aborted").and_then(Value::as_bool);
                let turn = if aborted == Some(true) {
                    Turn::Cancelled
                } else {
                    Turn::Failed { text }
                };
                self.seal(turn, span, sealed);
            }
            _ => {}
        }
    }

    fn go_on(&mut self, span: Span) {
        if self.open.is_none() {
            self.turn = Some(Turn::Open { reference: None });
            self.open = Some(span.start);
        }
    }

    fn seal(&mut self, turn: Turn, span: Span, sealed: &mut Vec<Sealed>) {
        self.turn = Some(turn.clone());
        sealed.push(Sealed {
            turn,
            span: Span {
                start: self.open.take().unwrap_or(span.start),
                end: span.end,
            },
            took: Vec::new(),
            answered: true,
        });
    }

    fn start(&mut self, record: &Value, span: Span) {
        let reference = record.get("id").and_then(Value::as_str);
        self.turn = Some(Turn::Open {
            reference: reference.map(str::to_owned),
        });
        self.open = Some(span.start);
    }

    pub fn turn(&self) -> Turn {
        self.turn.clone().unwrap_or(Turn::None)
    }
}

#[cfg(test)]
mod tests;

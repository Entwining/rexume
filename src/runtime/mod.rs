pub mod acp;
pub mod agy;
pub mod claude;
mod codex;
mod continuation;
pub mod control;
mod hook;
pub mod inbox;
mod input_request;
mod lines;
pub mod omp;
pub mod opencode;
mod parser;
pub mod pi;
mod receipt;
mod reopen;
#[cfg(test)]
pub(crate) mod tests;

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use clap::ValueEnum as _;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use serde_json::{Map, Value};

pub use codex::asked;
pub use continuation::{continuation_prompt, continuation_vetoed, is_continuation};
pub use input_request::{
    InputRequest, InputResponse, Interaction, Outcome, RequestOption, Resolution, Source,
};
pub use lines::{Lines, Taken, Tracker, last_opened, last_turn};
use lines::{Sealed, Span};
use parser::Parser;
pub use receipt::Receipt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Runtime {
    /// Claude Code
    Claude,
    /// Antigravity CLI
    Agy,
    /// Codex
    Codex,
    /// Pi
    Pi,
    /// oh-my-pi
    Omp,
    /// OpenCode
    #[value(name = "opencode")]
    OpenCode,
    /// An agent `rexume acp` runs, which reports it itself
    #[value(hide = true)]
    Acp,
}

impl Runtime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::Omp => "omp",
            Self::OpenCode => "opencode",
            Self::Acp => "acp",
        }
    }

    pub fn record(
        self,
        state_dir: &Path,
        native_id: &str,
        transcript: Option<&str>,
    ) -> Option<PathBuf> {
        match self {
            Self::Agy => Some(agy::record(state_dir, native_id)),
            Self::Claude => Some(claude::record(state_dir, native_id)),
            Self::Omp => Some(omp::record(state_dir, native_id)),
            Self::OpenCode => Some(opencode::record(state_dir, native_id)),
            Self::Acp => Some(acp::record(state_dir, native_id)),
            Self::Codex | Self::Pi => transcript.map(PathBuf::from),
        }
    }

    pub fn records(self, state_dir: &Path) -> Option<PathBuf> {
        match self {
            Self::Agy => Some(agy::records(state_dir)),
            Self::Claude => Some(claude::records(state_dir)),
            Self::Pi => Some(pi::records(state_dir)),
            Self::Omp => Some(omp::records(state_dir)),
            Self::OpenCode => Some(opencode::records(state_dir)),
            Self::Acp => Some(acp::records(state_dir)),
            Self::Codex => None,
        }
    }

    /// The records directory of each runtime that has one, with the name `conversation` stores.
    pub fn record_dirs(state_dir: &Path) -> impl Iterator<Item = (&'static str, PathBuf)> {
        Self::value_variants()
            .iter()
            .filter_map(|runtime| Some((runtime.as_str(), runtime.records(state_dir)?)))
    }

    /// Whether the turns are read from a record Rexume's own hooks, extension, or plugin writes, so
    /// that a conversation has one without a transcript.
    pub fn owns_record(self) -> bool {
        self.record(Path::new(""), "", None).is_some()
    }

    /// Runs once the session start with this hook input was reported.
    pub fn started(self, state_dir: &Path, input: &Value) -> Result<()> {
        match self {
            Self::Claude => claude::started(state_dir, input),
            _ => Ok(()),
        }
    }

    pub fn inbox(self, state_dir: &Path, native_id: &str) -> Option<PathBuf> {
        match self {
            Self::Pi => Some(pi::inbox(state_dir, native_id)),
            Self::Omp => Some(omp::inbox(state_dir, native_id)),
            Self::OpenCode => Some(opencode::inbox(state_dir, native_id)),
            Self::Acp => Some(acp::inbox(state_dir, native_id)),
            Self::Agy | Self::Claude | Self::Codex => None,
        }
    }

    /// An error means nothing was sent, so it can be sent again.
    pub fn send(self, target: &Target, state_dir: &Path, id: &str, text: &str) -> Result<Sent> {
        match self {
            Self::Claude if target.steer => claude::send(target, &claude::steer(id, text)),
            Self::Claude => claude::send(target, text),
            Self::Agy => agy::send(target, text),
            Self::Codex => codex::send(target, text),
            Self::Pi | Self::Omp | Self::OpenCode | Self::Acp => {
                let inbox = self
                    .inbox(state_dir, target.native_id)
                    .context("no inbox")?;
                inbox::send(&inbox, id, text, target.steer)
            }
        }
    }

    /// Whether `record` shows input received; `None` for a runtime whose record shows it only with
    /// the turn that took it in (`Sealed::received`): Claude Code's hooks see input before another
    /// hook can reject it, and nothing an ACP agent sends names the prompt it took in.
    fn received(self, record: &Value) -> Option<bool> {
        match self {
            Self::Agy | Self::Claude | Self::Acp => None,
            Self::Codex => Some(codex::received(record)),
            Self::Pi => Some(pi::received(record)),
            Self::Omp => Some(omp::received(record)),
            Self::OpenCode => Some(opencode::received(record)),
        }
    }

    /// When a signal ended process `pid`, which ran the conversation, as when a system's shutdown or
    /// logout ends every process before the Rex server stops; without `pid`, when a signal last
    /// ended any process that ran it. `None` when the records show no such end, or do not tell one
    /// from the user's, as Claude Code's and Codex's do not. omp's record names no process, so its
    /// last end stands for `pid`'s.
    pub fn killed_at(
        self,
        state_dir: &Path,
        c: &Conversation,
        pid: Option<i64>,
    ) -> Result<Option<i64>> {
        match self {
            Self::Pi => exit_of(&pi::exits(state_dir, &c.native_id), pid),
            Self::OpenCode => exit_of(&opencode::record(state_dir, &c.native_id), pid),
            Self::Omp => c
                .transcript
                .as_deref()
                .map_or(Ok(None), |t| omp::killed_at(Path::new(t))),
            Self::Acp => exit_of(&acp::record(state_dir, &c.native_id), pid),
            Self::Agy | Self::Claude | Self::Codex => Ok(None),
        }
    }

    /// Whether a turn the record shows ended may still be running. A Stop hook that blocks makes
    /// Claude Code go on after its `Stop`, which the record shows only once it stops again.
    pub fn works_after_end(self) -> bool {
        self == Self::Claude
    }

    /// Whether the runtime goes on with a turn the server's end cut off without being prompted.
    /// OpenCode's turns run in its own service, which a TUI's end does not stop, and the service
    /// prompts the turn on itself after its own restart.
    pub fn resumes_turns(self) -> bool {
        self == Self::OpenCode
    }

    /// Why a conversation Rexume did not start, as Rex's Program Resume starts one, gets no
    /// continuation prompt through `send`; `None` for a runtime that takes one. Codex runs a
    /// resumed conversation's session-start hook only when its next turn starts, so its report
    /// follows a prompt. The command omp reports to a terminal is `omp --restore`, which goes on
    /// with the turn its last process left unfinished.
    pub fn opened_without_prompt(self) -> Option<&'static str> {
        match self {
            Self::Agy => {
                Some("agy reports a conversation it resumed only once its next turn starts")
            }
            Self::Codex => {
                Some("codex reports a conversation it resumed only once its next turn starts")
            }
            Self::Omp => Some("omp goes on with a cut-off turn itself when a terminal resumes it"),
            Self::Claude | Self::Pi | Self::OpenCode | Self::Acp => None,
        }
    }
}

impl FromStr for Runtime {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> Result<Self> {
        Ok(match name {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "agy" => Self::Agy,
            "pi" => Self::Pi,
            "omp" => Self::Omp,
            "opencode" => Self::OpenCode,
            "acp" => Self::Acp,
            _ => bail!("unknown runtime {name}"),
        })
    }
}

impl FromSql for Runtime {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value
            .as_str()?
            .parse()
            .map_err(|e: anyhow::Error| FromSqlError::Other(e.into()))
    }
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Conversation {
    pub native_id: String,
    pub transcript: Option<String>,
    pub settings: Map<String, Value>,
}

impl Conversation {
    fn setting(&self, key: &str) -> Option<&str> {
        self.settings.get(key).and_then(Value::as_str)
    }

    fn setting_strings(&self, key: &str) -> impl Iterator<Item = &str> {
        self.settings
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }
}

pub struct Target<'a> {
    pub pid: Option<i64>,
    pub native_id: &'a str,
    pub transport: &'a Map<String, Value>,
    pub steer: bool,
}

#[derive(Debug)]
pub enum Sent {
    Handed,
    Accepted(String),
    Unknown(String),
}

impl Sent {
    pub fn recorded(sent: Result<Self>) -> (&'static str, Option<String>) {
        match sent {
            Ok(Self::Handed) => ("sent", None),
            Ok(Self::Accepted(receipt)) => ("accepted", Some(receipt)),
            Ok(Self::Unknown(why)) => ("unknown", Some(why)),
            Err(e) => ("pending", Some(format!("{e:#}"))),
        }
    }
}

pub fn token(id: &str) -> String {
    format!("[rexume {id}]")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Turn {
    None,
    /// `reference` names the turn as its runtime's integration does, for a cancel that must stop this
    /// turn and no other; `None` when the record does not name it.
    Open {
        reference: Option<String>,
    },
    Completed {
        reference: String,
        text: String,
    },
    Cancelled,
    Failed {
        text: String,
    },
}

impl Turn {
    pub fn describe(&self) -> &'static str {
        match self {
            Self::None => "the record shows no turn",
            Self::Open { .. } => "the record shows a turn nothing ended",
            Self::Completed { .. } => "the record shows the turn finished",
            Self::Cancelled => "the record shows the turn was cancelled",
            Self::Failed { .. } => "the record shows the turn failed",
        }
    }
}

/// When a signal ended process `pid`, or without it the last process a signal ended, by the lines
/// the Pi extension, the OpenCode plugin, or `rexume acp` wrote. Another process may have the same
/// session open, so a caller that knows the process the pane ran names it.
fn exit_of(exits: &Path, pid: Option<i64>) -> Result<Option<i64>> {
    lines::last_record(exits, "\"pid\"", |exit| {
        let ended = exit.get("pid").and_then(Value::as_i64)?;
        pid.is_none_or(|pid| pid == ended)
            .then(|| exit.get("at").and_then(Value::as_i64))
            .flatten()
    })
}

fn mentions(record: &Value, needle: &str) -> bool {
    match record {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|v| mentions(v, needle)),
        Value::Object(map) => map.values().any(|v| mentions(v, needle)),
        _ => false,
    }
}

fn content_texts(content: Option<&Value>) -> Vec<String> {
    match content {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|item| item.get("text").and_then(Value::as_str).map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn text_at(value: &Value, pointer: &str) -> String {
    crate::rex::str_at(value, pointer).unwrap_or("").to_owned()
}

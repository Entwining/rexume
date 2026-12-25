mod send;
pub use send::send;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{
    Lines, Sealed, Span, Turn, claude, hook, is_continuation, lines::last_record, text_at,
};
use crate::rex::{require_str, str_at};
use crate::store::new_id;

pub fn records(state_dir: &Path) -> PathBuf {
    state_dir.join("agy")
}

pub fn record(state_dir: &Path, id: &str) -> PathBuf {
    records(state_dir).join(format!("{id}.jsonl"))
}

/// A shared server can keep working after the TUI exits. Neither it nor an ACP or print
/// invocation owns a standalone conversation Rexume can reopen.
pub fn launch_flags(argv: &[String]) -> Option<Vec<String>> {
    if matches!(
        argv.get(1).map(String::as_str),
        Some("server" | "acp" | "agentview")
    ) {
        return None;
    }
    let mut args = argv.iter().skip(1);
    let mut kept = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let Some(option) = arg.strip_prefix('-') else {
            continue;
        };
        let mut parts = option.trim_start_matches('-').splitn(2, '=');
        let name = parts.next()?;
        let value = parts.next();
        match name {
            // Session settings can include sensitive values and access restrictions.
            "server" | "hub" | "remote-agent" | "p" | "print" | "prompt" | "settings" => {
                return None;
            }
            "sandbox" => kept.push(arg.clone()),
            "mode" | "model" | "effort" | "agent" => {
                let value = value.or_else(|| args.next().map(String::as_str))?;
                kept.push(format!("--{name}={value}"));
            }
            "i" | "prompt-interactive" | "r" | "conversation" | "resume" | "add-dir"
            | "project" | "log-file"
                if value.is_none() =>
            {
                args.next();
            }
            _ => {}
        }
    }
    Some(kept)
}

/// Only the first invocation of a turn needs the pane lookup. The hook also runs inside each
/// subagent, whose parent process is the foreground program too.
pub fn begin(state_dir: &Path, input: &Value) -> Result<bool> {
    if input["rootConversationId"] != input["conversationId"] {
        return Ok(false);
    }
    let id = require_str(input, "/conversationId")?;
    hook::validate(&id)?;
    match str_at(input, "/hookEventName") {
        Some("PreInvocation") => Ok(input["invocationNum"] == 0),
        Some("Stop") => {
            let path = record(state_dir, &id);
            let Some(start) = last_record(&path, "\"event\"", |r| Some(r.clone()))? else {
                return Ok(false);
            };
            if start["event"] == "start"
                && start["pid"].as_u64()
                    == crate::proc::program_above(std::process::id()).map(u64::from)
            {
                hook::append(&path, &id, &end(input, &start))?;
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

pub fn started(state_dir: &Path, input: &Value, pid: u32) -> Result<()> {
    let id = require_str(input, "/conversationId")?;
    let transcript = require_str(input, "/transcriptPath")?;
    let offset = crate::report::record_length(Path::new(&transcript))?;
    // A stopped server or Esc can leave no Stop. Carry the receipts of that invocation
    // into the record before the next one starts, including when it continues the turn.
    let path = record(state_dir, &id);
    let previous =
        last_record(&path, "\"event\"", |r| Some(r.clone()))?.filter(|r| r["event"] == "start");
    // agentapi leaves lastUserInput at the last human prompt, which can be the
    // continuation of an earlier turn. Only a new process can continue this one.
    let continuing = previous.as_ref().is_some_and(|r| r["pid"] != pid)
        && str_at(input, "/lastUserInput")
            .and_then(claude::leading_token)
            .is_some_and(is_continuation);
    let previous = previous
        .and_then(|r| response(&r).ok())
        .map(|r| r.tokens)
        .unwrap_or_default();
    hook::append(
        &path,
        &id,
        &json!({
            "event":"start", "at":crate::store::now_ms(),
            "pid":pid, "transcript":transcript,
            "offset":offset, "continue":continuing, "previous":previous
        }),
    )
}

fn message(line: &Value) -> Option<&str> {
    let (_, content) = str_at(line, "/content")?.split_once(" content=")?;
    claude::leading_token(content)
}

#[derive(Default)]
struct Response {
    answer: Option<String>,
    tokens: Vec<String>,
    cancelled: bool,
}

/// agy appends after a rewind, reusing step numbers. The hook's offset bounds the turn:
/// Alt+M adds USER_INPUT within it. A tool call's commentary is not a final answer.
fn response(start: &Value) -> Result<Response> {
    let path = require_str(start, "/transcript")?;
    let offset = start["offset"]
        .as_u64()
        .context("missing transcript offset")?;
    let mut result = Response::default();
    for line in Lines::new(Path::new(&path), offset).read()? {
        let line = line?;
        result.cancelled |= line["error"] == "context canceled by user";
        match str_at(&line, "/type") {
            Some("SYSTEM_MESSAGE") => result.tokens.extend(message(&line).map(str::to_owned)),
            Some("PLANNER_RESPONSE")
                if line["status"] == "DONE"
                    && line["tool_calls"].as_array().is_none_or(Vec::is_empty) =>
            {
                result.answer = str_at(&line, "/content")
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
            }
            _ => {}
        }
    }
    Ok(result)
}

fn end(input: &Value, start: &Value) -> Value {
    let Response { answer, tokens, .. } = response(start).unwrap_or_default();
    let (outcome, text) = match str_at(input, "/terminationReason") {
        Some("USER_CANCELED") => ("cancelled", String::new()),
        Some("NO_TOOL_CALL" | "INJECTED_RESPONSE" | "TERMINAL_STEP_TYPE") => match answer {
            Some(text) => ("completed", text),
            None => (
                "failed",
                "agy stopped without a readable final answer in its transcript".into(),
            ),
        },
        reason => {
            let reason = reason.unwrap_or("unknown reason");
            let text = match str_at(input, "/error").filter(|error| !error.is_empty()) {
                Some(error) => format!("agy stopped: {reason}: {error}"),
                None => format!("agy stopped: {reason}"),
            };
            ("failed", text)
        }
    };
    json!({"event":"end","outcome":outcome,"text":text,"tokens":tokens,"id":new_id()})
}

fn strings(value: &Value) -> impl Iterator<Item = String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
}

pub struct Idle {
    pub pid: i64,
    pub at: i64,
    /// A restore without a prompt can return an interrupted, waiting worker to idle on a new pid.
    pub reopened: bool,
}

#[derive(Default)]
pub struct Parser {
    turn: Option<Turn>,
    open: Option<Span>,
    start: Option<Value>,
    tokens: Vec<String>,
}

impl Parser {
    pub fn feed(&mut self, record: &Value, span: Span, sealed: &mut Vec<Sealed>) {
        match str_at(record, "/event") {
            Some("start") => {
                if self.open.is_some() {
                    self.tokens.extend(strings(&record["previous"]));
                }
                if record["continue"] != true {
                    self.seal(Turn::Cancelled, sealed);
                }
                self.open = Some(Span {
                    start: self.open.map_or(span.start, |s| s.start),
                    end: span.end,
                });
                self.start = Some(record.clone());
                self.turn = Some(Turn::Open { reference: None });
            }
            Some("end") => {
                let turn = match str_at(record, "/outcome") {
                    Some("completed") => Turn::Completed {
                        reference: text_at(record, "/id"),
                        text: text_at(record, "/text"),
                    },
                    Some("failed") => Turn::Failed {
                        text: text_at(record, "/text"),
                    },
                    Some("cancelled") => Turn::Cancelled,
                    _ => return,
                };
                if let Some(open) = &mut self.open {
                    open.end = span.end;
                    self.tokens.extend(strings(&record["tokens"]));
                    self.seal(turn, sealed);
                }
            }
            _ => {}
        }
    }

    /// Esc and a hangup both leave a running tool CANCELED. Only Esc returns the
    /// process to idle, even when it interrupts the model before the first token.
    pub fn check_cancel(&mut self, idle: Option<Idle>, sealed: &mut Vec<Sealed>) -> Result<()> {
        let Some(start) = &self.start else {
            return Ok(());
        };
        let cancelled = idle.is_some_and(|idle| {
            (idle.reopened || start["pid"] == idle.pid)
                && start["at"].as_i64().is_some_and(|at| at < idle.at)
        });
        let result = response(start)?;
        if result.cancelled || cancelled {
            self.tokens.extend(result.tokens);
            self.seal(Turn::Cancelled, sealed);
        }
        Ok(())
    }

    fn seal(&mut self, turn: Turn, sealed: &mut Vec<Sealed>) {
        if let Some(span) = self.open.take() {
            self.start = None;
            self.turn = Some(turn.clone());
            sealed.push(Sealed {
                turn,
                span,
                took: std::mem::take(&mut self.tokens),
                answered: true,
            });
        }
    }

    pub fn turn(&self) -> Turn {
        self.turn.clone().unwrap_or(Turn::None)
    }
}

#[cfg(test)]
mod tests;

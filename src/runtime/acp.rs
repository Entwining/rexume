//! An agent that Rexume runs through the Agent Client Protocol. `src/acp` is the agent's client and
//! writes the record these functions read.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::lines::last_record;
use super::{Conversation, Sealed, Span, Turn, inbox, text_at};
use crate::report::record_length;

/// The stop reason of an `end` the host wrote because the agent never answered.
pub const UNANSWERED: &str = "interrupted";

/// `argv` is the agent's command, `session_id` the agent's own ID of the session.
pub fn settings(
    argv: &[String],
    cwd: &str,
    session_id: Option<&str>,
    agent: &Value,
) -> Map<String, Value> {
    Map::from_iter([
        ("argv".to_owned(), json!(argv)),
        ("cwd".to_owned(), cwd.into()),
        ("session_id".to_owned(), json!(session_id)),
        ("agent".to_owned(), agent.clone()),
    ])
}

pub fn resume_argv(c: &Conversation) -> Vec<String> {
    ["rexume", "acp", "--resume", &c.native_id]
        .map(str::to_owned)
        .into()
}

pub fn records(state_dir: &Path) -> PathBuf {
    state_dir.join("acp")
}

pub fn record(state_dir: &Path, native_id: &str) -> PathBuf {
    records(state_dir).join(format!("{native_id}.jsonl"))
}

pub fn inbox(state_dir: &Path, native_id: &str) -> PathBuf {
    inbox::dir(&records(state_dir).join("inbox"), native_id)
}

/// Whether the host that reported when the record was `reported` long has recorded its exit. It can
/// stay in its pane after that, to wait for its agent, and takes no more messages.
pub fn has_ended(state_dir: &Path, native_id: &str, reported: i64) -> bool {
    let record = record(state_dir, native_id);
    let exits = last_record(&record, "\"type\"", |line| Some(line["type"] == "exit"));
    let grew = |length| i64::try_from(length).is_ok_and(|length| length > reported);
    matches!(exits, Ok(Some(true))) && record_length(&record).is_ok_and(grew)
}

/// A turn is the `prompt` line of a number and the `end` line of the same one. The prompt's tokens
/// count as received with an `end` that the agent's answer gave alone: an agent sends updates after
/// it has answered a prompt, so none of them shows that the next prompt arrived. An `end` without a
/// number is that of a conversation that sent no prompt. A host that was killed leaves its turn
/// without an `end`, which the prompt that continues it carries on, and any other prompt cancels it.
#[derive(Default)]
pub struct Parser {
    turn: Option<Turn>,
    open: Option<Open>,
}

struct Open {
    number: Option<u64>,
    start: u64,
    tokens: Vec<String>,
}

impl Parser {
    pub fn feed(&mut self, record: &Value, span: Span, sealed: &mut Vec<Sealed>) {
        let text = |key: &str| record.get(key).and_then(Value::as_str);
        let number = record.get("turn").and_then(Value::as_u64);
        match text("type") {
            Some("prompt") => {
                let tokens = strings(record.get("tokens"));
                match &mut self.open {
                    Some(open) if tokens.iter().any(|t| super::is_continuation(t)) => {
                        open.number = number;
                    }
                    open => {
                        let before = open.replace(Open {
                            number,
                            start: span.start,
                            tokens,
                        });
                        sealed.extend(before.map(|open| Sealed {
                            turn: Turn::Cancelled,
                            span: Span {
                                start: open.start,
                                end: span.start,
                            },
                            took: open.tokens,
                            answered: false,
                        }));
                    }
                }
                self.turn = Some(Turn::Open {
                    reference: number.map(|number| number.to_string()),
                });
            }
            Some("end") => {
                let turn = ended(record, number);
                // A record followed from the middle of a turn shows only its end.
                let open = self.open.take().filter(|open| open.number == number);
                sealed.push(Sealed {
                    turn: turn.clone(),
                    span: Span {
                        start: open.as_ref().map_or(span.start, |open| open.start),
                        end: span.end,
                    },
                    took: open.map(|open| open.tokens).unwrap_or_default(),
                    answered: text("stop_reason") != Some(UNANSWERED),
                });
                self.turn = Some(turn);
            }
            _ => {}
        }
    }

    pub fn turn(&self) -> Turn {
        self.turn.clone().unwrap_or(Turn::None)
    }
}

fn ended(record: &Value, number: Option<u64>) -> Turn {
    match record.get("stop_reason").and_then(Value::as_str) {
        // The last two cut the answer short.
        Some("end_turn" | "max_tokens" | "max_turn_requests") => Turn::Completed {
            reference: number.unwrap_or_default().to_string(),
            text: text_at(record, "/answer"),
        },
        Some("cancelled") => Turn::Cancelled,
        reason => Turn::Failed {
            text: record.get("error").and_then(Value::as_str).map_or_else(
                || format!("the turn ended with stop reason `{}`", reason.unwrap_or("")),
                str::to_owned,
            ),
        },
    }
}

fn strings(list: Option<&Value>) -> Vec<String> {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests;

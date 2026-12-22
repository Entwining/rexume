use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde_json::{Map, Value, json};

use super::answer::Answer;
use super::permission::Asked;
use super::record::Record;
use super::terminal::Style;
use super::{Host, Request, Turn, protocol};
use crate::report::{self, Report, Role};
use crate::runtime::acp::{self, UNANSWERED};
use crate::runtime::control::Outcome;
use crate::runtime::{Runtime, claude, inbox};
use crate::store::{create_private_dir, new_id};

/// The conversation. It exists before the agent starts, so that the task of a worker that cannot
/// start has a record that says why.
pub(super) struct Session<'a> {
    state_dir: &'a Path,
    pub argv: &'a [String],
    pub cwd: String,
    native_id: String,
    /// The agent's own ID of its session, once it has started one.
    pub id: Option<String>,
    pub record: Record,
    pub inbox: PathBuf,
    pub turns: u64,
}

impl<'a> Session<'a> {
    /// The record and the inbox exist before the report lets the daemon use them.
    pub fn create(state_dir: &'a Path, argv: &'a [String]) -> Result<Self> {
        let cwd = std::env::current_dir()?;
        let cwd = cwd.to_str().context("the working directory is not UTF-8")?;
        let native_id = new_id();
        create_private_dir(&acp::records(state_dir))?;
        let record = Record::create(&acp::record(state_dir, &native_id))?;
        let inbox = acp::inbox(state_dir, &native_id);
        create_private_dir(&inbox)?;
        let session = Self {
            state_dir,
            argv,
            cwd: cwd.to_owned(),
            native_id,
            id: None,
            record,
            inbox,
            turns: 0,
        };
        session.report(&Value::Null)?;
        Ok(session)
    }

    fn report(&self, agent: &Value) -> Result<()> {
        let Some(block) = std::env::var_os("REX_BLOCK") else {
            return Ok(());
        };
        let report = Report {
            native_id: self.native_id.clone(),
            role: Role::Own,
            transcript: None,
            // `rexume acp` cannot open an earlier session yet.
            resumable: false,
            settings: acp::settings(self.argv, &self.cwd, self.id.as_deref(), agent),
            record_length: None,
        };
        report::bind(
            self.state_dir,
            &block.to_string_lossy(),
            Runtime::Acp,
            report,
            Some(std::process::id()),
            self.record.length()?,
            Map::from_iter([("controls".to_owned(), json!(["answer", "cancel"]))]),
        )
    }

    pub fn control_dir(&self) -> PathBuf {
        Runtime::Acp.control_dir(self.state_dir, &self.native_id)
    }

    /// Records that the host stops before any prompt went out, as the end of a turn, so that a
    /// task's round ends with it.
    pub fn fail(&mut self, error: &str) -> Result<()> {
        self.record
            .append(&json!({ "type": "end", "stop_reason": UNANSWERED, "error": error }))
    }

    pub fn exit(&mut self, reason: &str) -> Result<()> {
        self.record
            .append(&json!({ "type": "exit", "reason": reason }))
    }
}

impl Host<'_> {
    pub(super) fn begin(&mut self, id: String) -> Result<()> {
        let agent = self.info.as_object().map_or(Value::Null, |info| {
            info.iter()
                .filter(|(key, _)| matches!(key.as_str(), "name" | "version"))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Map<_, _>>()
                .into()
        });
        let session = &mut self.session;
        session.record.append(&json!({
            "type": "session", "protocol": protocol::VERSION, "session_id": id, "agent": agent,
            "pid": self.agent.pid(), "started": self.started, "loaded": false,
        }))?;
        session.id = Some(id);
        session.report(&agent)?;
        let name = self.info["title"]
            .as_str()
            .or_else(|| self.info["name"].as_str())
            .unwrap_or("The agent");
        self.terminal.row(
            Style::Dim,
            &format!("{name} is ready. Enter sends a line; Ctrl-C cancels the turn, or quits."),
        );
        self.terminal.status("idle");
        self.take_prompt()
    }

    /// Starts the next turn when none runs: with what the person typed first, then with the inbox's
    /// oldest message.
    pub(super) fn take_prompt(&mut self) -> Result<()> {
        let session = &mut self.session;
        let Some(id) = &session.id else {
            return Ok(());
        };
        if self.awaited.is_some() || !self.agent.listens() {
            return Ok(());
        }
        let text = match self.typed.pop_front() {
            Some(text) => text,
            None => match inbox::take(&session.inbox) {
                Ok(Some(text)) => text,
                Ok(None) => return Ok(()),
                Err(e) => {
                    self.terminal.print(Style::Dim, &format!("{e:#}"));
                    return Ok(());
                }
            },
        };
        session.turns += 1;
        let number = session.turns;
        let tokens: Vec<&str> = claude::leading_token(&text).into_iter().collect();
        session
            .record
            .append(&json!({ "type": "prompt", "turn": number, "tokens": tokens }))?;
        let params = protocol::prompt(id, &text);
        self.terminal.print(Style::Bold, &format!("> {text}"));
        self.terminal.status("working");
        let turn = Box::new(Turn {
            number,
            answer: Answer::default(),
            asked: Asked::default(),
            cancel: None,
        });
        self.request(Request::Prompt(turn), "session/prompt", &params)
    }

    /// Records the end of `turn` before the pane's status and a cancel's outcome show it. What the
    /// agent asked in the turn and nobody answered ends with it.
    pub(super) fn finish(&mut self, turn: Turn, reason: &str, error: Option<&str>) -> Result<()> {
        let mut line = json!({ "type": "end", "turn": turn.number, "stop_reason": reason });
        let answer = turn.answer.text.as_str();
        let (status, shown) = match (reason, error) {
            ("end_turn" | "max_tokens" | "max_turn_requests", _) => {
                line["answer"] = answer.into();
                ("done", None)
            }
            ("cancelled", _) => ("idle", Some("Cancelled.".to_owned())),
            ("refusal", _) if !answer.is_empty() => {
                line["error"] = format!("the agent refused to go on: {answer}").into();
                ("error", Some("The agent refused to go on.".to_owned()))
            }
            (_, Some(error)) => {
                line["error"] = error.into();
                ("error", Some(format!("The turn failed: {error}")))
            }
            _ => (
                "error",
                Some(format!("The turn ended with stop reason `{reason}`.")),
            ),
        };
        self.session.record.append(&line)?;
        if let Some(cancel) = turn.cancel {
            let outcome = match line.get("answer") {
                Some(_) => Outcome::Completed,
                None => Outcome::Cancelled,
            };
            cancel.done(outcome, None)?;
        }
        self.terminal.offer(0);
        self.terminal.end_stream();
        if let Some(shown) = shown {
            self.terminal.print(Style::Dim, &shown);
        }
        self.terminal.status(status);
        Ok(())
    }
}

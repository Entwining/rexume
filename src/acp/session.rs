use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde_json::{Map, Value, json};

use super::answer::Answer;
use super::permission::Asked;
use super::record::Record;
use super::terminal::Style;
use super::{Host, Request, Turn, agent, protocol};
use crate::report::{self, Report, Role};
use crate::runtime::acp::{self, UNANSWERED};
use crate::runtime::control::Outcome;
use crate::runtime::{Runtime, claude, inbox};
use crate::store::{create_private_dir, new_id};

mod reopen;

/// The conversation. It exists before the agent starts, so that the task of a worker that cannot
/// start has a record that says why.
pub(super) struct Session<'a> {
    state_dir: &'a Path,
    pub argv: Vec<String>,
    pub cwd: String,
    native_id: String,
    /// The agent's own ID of its session, once it has started one.
    pub id: Option<String>,
    /// `agentInfo`, as the conversation's settings keep it.
    agent: Value,
    pub resumable: bool,
    pub record: Record,
    pub inbox: PathBuf,
    pub turns: u64,
    /// The turn the last host left open, until a prompt continues it or this host ends it.
    cut: Option<u64>,
    last_agent: Option<(i64, i64)>,
}

impl<'a> Session<'a> {
    pub fn create(state_dir: &'a Path, argv: Vec<String>) -> Result<Self> {
        let cwd = std::env::current_dir()?;
        let cwd = cwd.to_str().context("the working directory is not UTF-8")?;
        Self::open(state_dir, new_id(), argv, cwd.to_owned())
    }

    /// The record and both directories exist before a report lets the daemon and the owner use them.
    fn open(
        state_dir: &'a Path,
        native_id: String,
        argv: Vec<String>,
        cwd: String,
    ) -> Result<Self> {
        create_private_dir(&acp::records(state_dir))?;
        let record = Record::open(&acp::record(state_dir, &native_id))?;
        let past = record.past()?;
        let inbox = acp::inbox(state_dir, &native_id);
        create_private_dir(&inbox)?;
        create_private_dir(&Runtime::Acp.control_dir(state_dir, &native_id))?;
        Ok(Self {
            state_dir,
            argv,
            cwd,
            native_id,
            id: None,
            agent: Value::Null,
            resumable: false,
            record,
            inbox,
            turns: past.turns,
            cut: past.cut,
            last_agent: past.agent,
        })
    }

    /// What comes before the agent's start.
    pub fn enter(&self) -> Result<()> {
        self.report()?;
        if let Some((pid, started)) = self.last_agent {
            agent::wait_for_last(pid, started)?;
        }
        std::env::set_current_dir(&self.cwd)
            .with_context(|| format!("failed to enter `{}`", self.cwd))
    }

    fn report(&self) -> Result<()> {
        let Some(block) = std::env::var_os("REX_BLOCK") else {
            return Ok(());
        };
        let report = Report {
            native_id: self.native_id.clone(),
            role: Role::Own,
            transcript: None,
            resumable: self.resumable,
            settings: acp::settings(&self.argv, &self.cwd, self.id.as_deref(), &self.agent),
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

    /// Whether the turn the last host left open is to go on.
    pub fn continues(&self) -> bool {
        self.cut.is_some()
    }

    pub fn control_dir(&self) -> PathBuf {
        Runtime::Acp.control_dir(self.state_dir, &self.native_id)
    }

    /// Records that the host stops before it sent a prompt, as the end of the turn it was to
    /// continue or else of a turn without a number, so that a task's round ends with it.
    pub fn fail(&mut self, error: &str) -> Result<()> {
        if self.turns == 0 {
            return self
                .record
                .append(&json!({ "type": "end", "stop_reason": UNANSWERED, "error": error }));
        }
        self.close_cut(error)
    }

    fn begin_turn(&mut self, text: &str) -> Result<()> {
        self.turns += 1;
        self.cut = None;
        let tokens: Vec<&str> = claude::leading_token(text).into_iter().collect();
        self.record
            .append(&json!({ "type": "prompt", "turn": self.turns, "tokens": tokens }))
    }

    pub fn exit(&mut self, reason: &str) -> Result<()> {
        self.record
            .append(&json!({ "type": "exit", "reason": reason }))
    }
}

impl Host<'_> {
    pub(super) fn begin(&mut self, loaded: bool) -> Result<()> {
        let agent: Value = self.info.as_object().map_or(Value::Null, |info| {
            info.iter()
                .filter(|(key, _)| matches!(key.as_str(), "name" | "version"))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Map<_, _>>()
                .into()
        });
        let session = &mut self.session;
        session.record.append(&json!({
            "type": "session", "protocol": protocol::VERSION, "session_id": session.id,
            "agent": agent, "pid": self.agent.pid(), "started": self.started, "loaded": loaded,
        }))?;
        session.agent = agent;
        session.report()?;
        let name = self.info["title"]
            .as_str()
            .or_else(|| self.info["name"].as_str())
            .unwrap_or("The agent");
        self.terminal.row(
            Style::Dim,
            &format!("{name} is ready. Enter sends a line; Ctrl-C cancels the turn, or quits."),
        );
        self.take_prompt()?;
        if self.awaited.is_none() {
            self.terminal.status("idle");
        }
        Ok(())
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
        let params = protocol::prompt(id, &text);
        if let Some(why) = session.drop_continuation(&text)? {
            self.terminal
                .print(Style::Dim, &format!("Nothing is continued: {why}."));
            return self.take_prompt();
        }
        session.begin_turn(&text)?;
        self.terminal.print(Style::Bold, &format!("> {text}"));
        self.terminal.status("working");
        let turn = Box::new(Turn {
            number: session.turns,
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

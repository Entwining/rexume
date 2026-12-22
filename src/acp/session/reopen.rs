//! What a host does about the turn, the controls, and the messages that the last one left.

use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use rusqlite::OptionalExtension as _;
use serde_json::{Value, json};

use super::Session;
use crate::runtime::acp::UNANSWERED;
use crate::runtime::control::{Claimed, Operation, Outcome, Winner, unclaimed};
use crate::runtime::{self, Runtime, claude, inbox};
use crate::store::Store;

impl<'a> Session<'a> {
    /// Opens the conversation again once no other host has it. A turn that was cut off stays open
    /// only when the caller `continues` it and nothing forbids that.
    pub fn reopen(state_dir: &'a Path, native_id: &str, continues: bool) -> Result<Self> {
        let saved: Option<(Value, bool)> = Store::open(state_dir)?
            .conn()
            .query_row(
                "SELECT settings, resumable FROM conversation
                 WHERE runtime = 'acp' AND native_id = ?1",
                [native_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (mut settings, resumable) =
            saved.with_context(|| format!("`rexume acp` has no conversation `{native_id}`"))?;
        ensure!(resumable, "the conversation's agent cannot reopen it");
        let argv = serde_json::from_value(settings["argv"].take())?;
        let cwd = serde_json::from_value(settings["cwd"].take())?;
        let mut session = Self::open(state_dir, native_id.to_owned(), argv, cwd)?;
        session.id = Some(serde_json::from_value(settings["session_id"].take())?);
        session.agent = settings["agent"].take();
        session.resumable = true;
        session.close_left()?;
        let ended = "the process that ran the turn ended, and the turn was not continued";
        if let Some(why) = session.withheld().or((!continues).then_some(ended)) {
            session.close_cut(why)?;
        }
        Ok(session)
    }

    /// Why the turn the last host left open must not go on.
    fn withheld(&self) -> Option<&'static str> {
        let Some(turn) = self.cut else {
            return Some("the turn that was cut off has ended");
        };
        runtime::continuation_vetoed(
            Runtime::Acp,
            self.state_dir,
            &self.native_id,
            &self.record.path,
            Some(&turn.to_string()),
        )
    }

    fn cancel_of_cut(&self) -> Option<Operation> {
        let turn = self.cut?.to_string();
        Some(Operation::cancel_of(&self.control_dir(), &turn))
    }

    /// Closes what the owner asked of the last host and it did not take up.
    fn close_left(&self) -> Result<()> {
        for operation in unclaimed(&self.control_dir())? {
            match operation.claim(Winner::Owner) {
                Ok(Some(claimed)) => self.close(&operation, claimed)?,
                Ok(None) => {}
                Err(e) => eprintln!("{e:#}"),
            }
        }
        Ok(())
    }

    /// Ends an operation that is about no turn or request of this host.
    pub fn close(&self, operation: &Operation, claimed: Claimed) -> Result<()> {
        if self.cancel_of_cut().is_some_and(|cut| cut == *operation) {
            claimed.done(Outcome::Closed, Some("turn_cut_off"))
        } else {
            claimed.over()
        }
    }

    /// Ends the turn the last host left open: as cancelled when that was asked for, which does not
    /// say that its work stopped then.
    pub(super) fn close_cut(&mut self, why: &str) -> Result<()> {
        let (Some(turn), Some(cancel)) = (self.cut, self.cancel_of_cut()) else {
            return Ok(());
        };
        self.close_left()?;
        let reason = if cancel.has_intent() {
            "cancelled"
        } else {
            UNANSWERED
        };
        self.record
            .append(&json!({ "type": "end", "turn": turn, "stop_reason": reason, "error": why }))?;
        self.cut = None;
        Ok(())
    }

    /// `fail` for a session that is lost: the messages in the inbox, which nothing will send, fail
    /// too, each as a turn of its own.
    pub fn fail_waiting(&mut self, error: &str) -> Result<()> {
        self.close_cut(error)?;
        let error = format!("the message was not delivered: {error}");
        while let Some(text) = inbox::take(&self.inbox)? {
            self.begin_turn(&text)?;
            self.record.append(&json!({
                "type": "end", "turn": self.turns, "stop_reason": UNANSWERED, "error": error,
            }))?;
        }
        Ok(())
    }

    /// Drops a continuation when no turn may go on with it, and says why.
    pub(super) fn drop_continuation(&mut self, text: &str) -> Result<Option<&'static str>> {
        let Some(token) = claude::leading_token(text).filter(|t| runtime::is_continuation(t))
        else {
            return Ok(None);
        };
        let Some(why) = self.withheld() else {
            return Ok(None);
        };
        self.record
            .append(&json!({ "type": "dropped", "tokens": [token] }))?;
        self.close_cut(why)?;
        Ok(Some(why))
    }
}

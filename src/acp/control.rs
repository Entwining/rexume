//! How a permission the agent asks for is answered and a turn cancelled: by the person in the pane,
//! by the conversation's owner through the control directory, or by the agent. Whoever is first
//! holds the operation's claim, which is on disk before the agent hears anything.

use anyhow::Result;
use serde_json::Value;

use super::editor::KEYS;
use super::permission::{Asked, Permission};
use super::terminal::Style;
use super::{Host, Request, Turn, protocol};
use crate::runtime::control::{self, Claimed, Operation, Winner, unclaimed};
use crate::runtime::{InputResponse, Outcome, Source};

impl Host<'_> {
    fn turn(&mut self) -> Option<&mut Turn> {
        match &mut self.awaited {
            Some((_, Request::Prompt(turn))) => Some(turn),
            _ => None,
        }
    }

    fn asked(&mut self) -> Option<&mut Asked> {
        self.turn().map(|turn| &mut turn.asked)
    }

    /// The agent asks whether a tool may run. Version 1 of the protocol has it ask only during a
    /// turn.
    pub(super) fn ask(&mut self, id: &Value, params: &Value) -> Result<()> {
        let Some(turn) = self.turn() else {
            let cancelled = protocol::response(id, &protocol::permission(None));
            return self.agent.send(&cancelled, &self.queue);
        };
        turn.asked.add(id, params);
        if turn.cancel.is_some() {
            self.answer(0, Winner::Cancel)?;
        }
        self.go_on()
    }

    /// Once the agent was given every answer, records them and presents the next request.
    pub(super) fn go_on(&mut self) -> Result<()> {
        let Some((_, Request::Prompt(turn))) = &mut self.awaited else {
            return Ok(());
        };
        if !self.agent.told() {
            return Ok(());
        }
        let answered = !turn.asked.answered.is_empty();
        for (id, claimed) in turn.asked.answered.drain(..) {
            let (outcome, done) = match claimed.option {
                Some(_) => (Outcome::Selected, control::Outcome::Selected),
                None => (Outcome::Cancelled, control::Outcome::Cancelled),
            };
            let mut line = serde_json::to_value(InputResponse {
                outcome,
                option: claimed.option.clone(),
                by: Some(claimed.source),
            })?;
            line["type"] = "permission_end".into();
            line["turn"] = turn.number.into();
            line["id"] = id.into();
            self.session.record.append(&line)?;
            claimed.done(done, None)?;
        }
        if answered && turn.asked.waiting.is_empty() {
            self.terminal.status("working");
        }
        self.present()
    }

    fn present(&mut self) -> Result<()> {
        let Some((_, Request::Prompt(turn))) = &mut self.awaited else {
            return Ok(());
        };
        let Some(permission) = turn.asked.waiting.front() else {
            return Ok(());
        };
        if turn.asked.presented {
            return Ok(());
        }
        let mut line = serde_json::to_value(&permission.request)?;
        line["turn"] = turn.number.into();
        self.session.record.append(&line)?;
        self.terminal.status("blocked:kind=permission");
        self.terminal.end_stream();
        let request = &permission.request;
        let title = format!("Permission: {}", request.title);
        let whole = self.terminal.row(Style::Bold, &title);
        let input = request.input_preview.as_ref();
        if let Some(input) = input.or((!whole).then_some(&request.title))
            && !(whole && *input == request.title)
        {
            self.terminal.quote(input);
        }
        if request.truncated == Some(true) {
            self.terminal.print(Style::Dim, "(cut here)");
        }
        for (key, (_, name)) in KEYS.chars().zip(&permission.options) {
            self.terminal.row(Style::Plain, &format!("  {key}  {name}"));
        }
        self.terminal.row(
            Style::Dim,
            "Tab, then an option's key, answers. Ctrl-C on an empty line cancels the turn.",
        );
        self.terminal.offer(permission.options.len());
        turn.asked.presented = true;
        Ok(())
    }

    pub(super) fn choose(&mut self, at: usize) -> Result<()> {
        let Some(option) = self
            .asked()
            .and_then(|asked| asked.presented())
            .and_then(|permission| permission.options.get(at))
            .map(|(id, _)| id.clone())
        else {
            return Ok(());
        };
        self.answer(0, Winner::Pane { option: &option })?;
        self.go_on()
    }

    pub(super) fn withdraw(&mut self, id: &Value) -> Result<()> {
        let at = self
            .asked()
            .and_then(|asked| asked.waiting.iter().position(|p| p.wire_id == *id));
        let Some(at) = at else {
            return Ok(());
        };
        self.answer(at, Winner::Agent)?;
        self.go_on()
    }

    fn answer(&mut self, at: usize, winner: Winner) -> Result<()> {
        match self.claim(at, winner)? {
            Some((permission, claimed)) => self.respond(permission, claimed),
            None => Ok(()),
        }
    }

    fn claim(&mut self, at: usize, winner: Winner) -> Result<Option<(Permission, Claimed)>> {
        let dir = self.session.control_dir();
        let Some(permission) = self.asked().and_then(|asked| asked.take(at)) else {
            return Ok(None);
        };
        let claimed = Operation::answer_to(&dir, &permission.request.id).claim(winner)?;
        Ok(claimed.map(|claimed| (permission, claimed)))
    }

    fn respond(&mut self, permission: Permission, claimed: Claimed) -> Result<()> {
        let option = claimed.option.as_deref();
        let outcome = protocol::permission(option);
        let response = protocol::response(&permission.wire_id, &outcome);
        self.agent.send(&response, &self.queue)?;
        let name = permission
            .options
            .iter()
            .find(|(id, _)| Some(id.as_str()) == option)
            .map_or("", |(_, name)| name);
        let shown = match claimed.source {
            Source::Owner => format!("The task's owner answered: {name}"),
            Source::Pane => format!("Answered: {name}"),
            Source::Cancel => format!("Not answered: {}", permission.request.title),
            Source::Agent => format!("The agent withdrew: {}", permission.request.title),
        };
        self.terminal.row(Style::Dim, &shown);
        let Some(asked) = self.asked() else {
            return Ok(());
        };
        asked.answered.push((permission.request.id, claimed));
        if !asked.presented {
            self.terminal.offer(0);
        }
        Ok(())
    }

    /// Takes up what the owner asked for, or closes it when it is not about the request presented
    /// or the turn running now.
    pub(super) fn take_controls(&mut self) -> Result<()> {
        let dir = self.session.control_dir();
        for operation in unclaimed(&dir)? {
            let claimed = match operation.claim(Winner::Owner) {
                Ok(Some(claimed)) => claimed,
                Ok(None) => continue,
                Err(e) => {
                    self.terminal.print(Style::Dim, &format!("{e:#}"));
                    continue;
                }
            };
            let turn = self.turn();
            let running = turn.as_ref().map(|turn| turn.number.to_string());
            let presented = turn
                .and_then(|turn| turn.asked.presented())
                .map(|permission| permission.request.id.clone());
            if presented.is_some_and(|id| operation == Operation::answer_to(&dir, &id)) {
                if let Some(permission) = self.asked().and_then(|asked| asked.take(0)) {
                    self.respond(permission, claimed)?;
                }
            } else if running.is_some_and(|turn| operation == Operation::cancel_of(&dir, &turn)) {
                self.cancel(claimed)?;
            } else {
                self.session.close(&operation, claimed)?;
            }
        }
        self.go_on()
    }

    /// Returns false when there is no turn to cancel, or it is being cancelled already. The person's
    /// cancel is an owner's that also asks for itself, so that a restore does not continue the turn
    /// either, and that an owner who cancels too reads the one outcome.
    pub(super) fn cancel_in_pane(&mut self) -> Result<bool> {
        let dir = self.session.control_dir();
        let Some(turn) = self.turn().filter(|turn| turn.cancel.is_none()) else {
            return Ok(false);
        };
        let operation = Operation::cancel_of(&dir, &turn.number.to_string());
        operation.intend(None)?;
        if let Some(claimed) = operation.claim(Winner::Owner)? {
            self.cancel(claimed)?;
        }
        self.go_on()?;
        Ok(true)
    }

    fn cancel(&mut self, claimed: Claimed) -> Result<()> {
        if let Some(turn) = self.turn() {
            turn.cancel = Some(claimed);
        }
        let mut open = Vec::new();
        while let Some(request) = self.claim(0, Winner::Cancel)? {
            open.push(request);
        }
        // Before the responses: an agent that reads those first, such as Qwen Code, can end the turn
        // as finished on a cancelled permission.
        let session = self.session.id.as_deref().unwrap_or("");
        self.agent.send(&protocol::cancel(session), &self.queue)?;
        self.terminal.end_stream();
        self.terminal.row(
            Style::Dim,
            "Cancelling the turn. Ctrl-C on an empty line now closes the agent.",
        );
        for (permission, claimed) in open {
            self.respond(permission, claimed)?;
        }
        Ok(())
    }
}

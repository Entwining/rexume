//! A cancel of a Claude Code worker's turn. No process of Rexume's watches the conversation's
//! control directory while the turn runs, so the owner's command claims the cancel and names the
//! turn to the plugin on the messaging socket; the plugin aborts that turn and no other, and
//! records its end.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};

use super::super::lines::Lines;
use super::super::{Runtime, Target, Turn};
use super::{Parser, connect, record, write_line};
use crate::event::Queue;
use crate::runtime::control::{Control, Operation, Outcome, Winner};

pub fn cancel(target: &Target, state_dir: &Path, turn: &str, until: Instant) -> Result<()> {
    let control = Control::Cancel { turn };
    let operation = Operation::new(Runtime::Claude, state_dir, target.native_id, &control)
        .context("the turn's reference names no file")?;
    let mut stream = connect(target)?;
    let Some(claimed) = operation.claim(Winner::Owner)? else {
        return Ok(());
    };
    let ended = write_line(&mut stream, &format!("[rexume cancel {turn}]"))
        .map_err(Into::into)
        .and_then(|()| end_of(turn, &record(state_dir, target.native_id), until));
    match ended {
        Ok(Some(Turn::Completed { .. })) => claimed.done(Outcome::Completed, None),
        Ok(Some(_)) => claimed.done(Outcome::Cancelled, None),
        Ok(None) => Ok(()),
        // The plugin may have the cancel all the same, so the claim stays without an outcome.
        Err(e) => {
            log::warn!("the outcome of the cancel is not known: {e:#}");
            Ok(())
        }
    }
}

/// How the record shows that `turn` ended, or its continuation; `None` while it does not at `until`.
fn end_of(turn: &str, record: &Path, until: Instant) -> Result<Option<Turn>> {
    let mut queue = Queue::new()?;
    queue.file(record, 0)?;
    let mut lines = Lines::new(record, 0);
    let mut parser = Parser::default();
    let mut ran = false;
    loop {
        let mut batch = lines.read()?;
        while let Some(line) = batch.next_spanned() {
            let (line, span) = line?;
            let mut sealed = Vec::new();
            parser.feed(&line, span, &mut sealed);
            if ran && let Some(ended) = sealed.pop() {
                return Ok(Some(ended.turn));
            }
            // A continuation carries the turn on under another ID.
            ran |= matches!(parser.turn(), Turn::Open { reference } if reference.as_deref() == Some(turn));
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        queue.wait(Some(left))?;
    }
}

#[cfg(test)]
mod tests;

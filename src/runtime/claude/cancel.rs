//! `rexume claude-cancel`, which the plugin keeps for as long as Claude Code has the conversation
//! open: it takes up the cancels that the owner of the conversation's task asks for. It claims a
//! cancel, writes the turn's ID as a line for the plugin, which aborts that turn and no other, and
//! writes how the turn ended once the conversation's record shows it. Its input carries nothing and
//! ends with Claude Code or the plugin's load.

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use nix::sys::signal::{SigSet, Signal};

use super::super::lines::Lines;
use super::super::{Runtime, Turn};
use super::{Parser, record};
use crate::event::{Queue, Token};
use crate::runtime::control::{Claimed, Outcome, Winner, unclaimed};
use crate::store::create_private_dir;

const INPUT: Token = 0;
const CONTROL: Token = 1;
const RECORD: Token = 2;
const STOP: Token = 3;

/// Claude Code closes the input, sends `SIGTERM` about 20 ms later, and kills what still runs 2
/// seconds after that (observed on Claude Code 2.1.355).
const FINISH: Duration = Duration::from_secs(1);

pub fn run(state_dir: &Path, native_id: &str) -> Result<()> {
    SigSet::from(Signal::SIGTERM).thread_block()?;
    let input = std::io::stdin().as_fd().try_clone_to_owned()?;
    let block = std::env::var("REX_BLOCK").ok();
    let conversation = (state_dir, native_id, block.as_deref());
    follow(conversation, &input.into(), &mut std::io::stdout())
}

fn follow(
    (state_dir, native_id, block): (&Path, &str, Option<&str>),
    input: &File,
    out: &mut impl Write,
) -> Result<()> {
    let dir = Runtime::Claude.control_dir(state_dir, native_id);
    let record = record(state_dir, native_id);
    create_private_dir(&dir)?;
    let mut queue = Queue::new()?;
    queue.read(input.as_fd(), INPUT)?;
    queue.signal(Signal::SIGTERM, STOP)?;
    queue.file(&dir, CONTROL)?;
    let mut cancels = Vec::new();
    loop {
        // The next event tries again what an error, such as a full disk, left undone.
        let taken = take_up((&dir, block), &record, &mut queue, &mut cancels, out);
        if let Err(e) = taken.and_then(|()| settle(&mut cancels)) {
            log::warn!("{e:#}");
        }
        if cancels.is_empty() {
            queue.forget_file(RECORD);
        }
        let fired = queue.wait(None)?;
        if fired.iter().any(|f| matches!(f.token, INPUT | STOP)) {
            return finish(&record, cancels);
        }
    }
}

/// A plugin that Claude Code reloads is let go as the cancelled turn ends, before the record shows
/// the end.
fn finish(record: &Path, mut cancels: Vec<Cancel>) -> Result<()> {
    let until = Instant::now() + FINISH;
    let mut queue = Queue::new()?;
    queue.file(record, RECORD)?;
    loop {
        settle(&mut cancels)?;
        let left = until.saturating_duration_since(Instant::now());
        if cancels.is_empty() || left.is_zero() {
            return Ok(());
        }
        queue.wait(Some(left))?;
    }
}

fn take_up(
    (dir, block): (&Path, Option<&str>),
    record: &Path,
    queue: &mut Queue,
    cancels: &mut Vec<Cancel>,
    out: &mut impl Write,
) -> Result<()> {
    for operation in unclaimed(dir)? {
        let Some(turn) = operation.cancelled_turn() else {
            continue;
        };
        if operation.is_for_another(block)? {
            continue;
        }
        let Some(claimed) = operation.claim(Winner::Owner)? else {
            continue;
        };
        if cancels.is_empty() {
            queue.file(record, RECORD)?;
        }
        cancels.push(Cancel {
            claimed,
            end: End::new(turn, record),
        });
        writeln!(out, "{turn}")?;
        out.flush()?;
    }
    Ok(())
}

fn settle(cancels: &mut Vec<Cancel>) -> Result<()> {
    for i in (0..cancels.len()).rev() {
        let Some(ended) = cancels[i].end.read()? else {
            continue;
        };
        let outcome = match ended {
            Turn::Completed { .. } => Outcome::Completed,
            _ => Outcome::Cancelled,
        };
        cancels.swap_remove(i).claimed.done(outcome, None)?;
    }
    Ok(())
}

struct Cancel {
    claimed: Claimed,
    end: End,
}

/// Reads on in the record until it shows how `turn`, or its continuation, ended.
struct End {
    turn: String,
    lines: Lines,
    parser: Parser,
    ran: bool,
}

impl End {
    fn new(turn: &str, record: &Path) -> Self {
        Self {
            turn: turn.to_owned(),
            lines: Lines::new(record, 0),
            parser: Parser::default(),
            ran: false,
        }
    }

    /// `None` while the turn runs.
    fn read(&mut self) -> Result<Option<Turn>> {
        let mut batch = self.lines.read()?;
        while let Some(line) = batch.next_spanned() {
            let (line, span) = line?;
            let mut sealed = Vec::new();
            self.parser.feed(&line, span, &mut sealed);
            if self.ran
                && let Some(ended) = sealed.pop()
            {
                return Ok(Some(ended.turn));
            }
            // A continuation carries the turn on under another ID.
            self.ran |= matches!(self.parser.turn(), Turn::Open { reference } if reference.as_deref() == Some(&self.turn));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests;

//! The side of an operation's files that resolves a request or stops a turn: the integration, or
//! the owner's command where that sends the control itself.

use anyhow::{Context, Result};

use super::{Claim, Done, Intent, Operation, Outcome, Source};
use crate::store::now_ms;

/// Who resolves the operation. A person's choice in the pane carries its option; the owner's is
/// read from the intent and nowhere else.
#[derive(Clone, Copy)]
pub enum Winner<'a> {
    Owner,
    Pane { option: &'a str },
    Cancel,
    Agent,
}

/// Held by the one process whose claim has the operation, which alone may write how it ended.
pub struct Claimed<'a>(&'a Operation);

impl Operation {
    /// `None` when another claim was first: the caller then sends nothing and writes nothing.
    pub fn claim(&self, winner: Winner) -> Result<Option<Claimed<'_>>> {
        let (source, option) = match winner {
            Winner::Owner => (Source::Owner, self.intended()?.option),
            Winner::Pane { option } => (Source::Pane, Some(option.to_owned())),
            Winner::Cancel => (Source::Cancel, None),
            Winner::Agent => (Source::Agent, None),
        };
        let claim = Claim {
            source,
            option,
            pid: i64::from(std::process::id()),
            at: now_ms(),
        };
        Ok(self.publish("claim", &claim)?.then_some(Claimed(self)))
    }

    fn intended(&self) -> Result<Intent> {
        self.read("intent")
            .with_context(|| format!("no intent for {}", self.name))?
    }
}

impl Claimed<'_> {
    pub fn done(self, outcome: Outcome, reason: Option<&str>) -> Result<()> {
        let done = Done {
            outcome,
            reason: reason.map(str::to_owned),
        };
        self.0.publish("done", &done)?;
        Ok(())
    }
}

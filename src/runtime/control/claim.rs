//! The side of an operation's files that resolves a request or stops a turn: the integration's.

use std::path::Path;

use anyhow::{Context, Result};

use super::{Claim, Done, Intent, Operation, Outcome, Source};
use crate::runtime::Runtime;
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
pub struct Claimed {
    operation: Operation,
    pub source: Source,
    pub option: Option<String>,
}

/// The operations in the control directory `dir` that were asked for and that nothing has taken up.
pub fn unclaimed(dir: &Path) -> Result<Vec<Operation>> {
    let mut asked = Vec::new();
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("failed to read `{}`", dir.display()))?;
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "intent")
            && !path.with_extension("claim").exists()
            && let Some(name) = path.file_stem().and_then(|name| name.to_str())
        {
            asked.push(Operation::named(dir, name.to_owned()));
        }
    }
    Ok(asked)
}

/// A control intent that may still take effect. Check the original files even
/// after the owner's command timed out, without publishing another intent.
pub(crate) fn unsettled(dir: &Path) -> Result<Option<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "intent")
            && let Some(name) = path.file_stem().and_then(|s| s.to_str())
        {
            let mut operation = Operation::named(dir, name.to_owned());
            operation.option = operation.intended()?.option;
            if !matches!(
                operation.look()?.map(|look| look.state),
                Some(super::State::Confirmed { .. } | super::State::Closed { .. })
            ) {
                return Ok(Some(name.to_owned()));
            }
        }
    }
    Ok(None)
}

/// As the integration names them, whose own references can all name a file. It learns an answer's
/// option from the claim.
impl Operation {
    pub fn answer_to(dir: &Path, request: &str) -> Self {
        Self::named(dir, format!("answer-{request}"))
    }

    pub fn cancel_of(dir: &Path, turn: &str) -> Self {
        Self::named(dir, format!("cancel-{turn}"))
    }

    /// The turn, when the operation cancels one.
    pub fn cancelled_turn(&self) -> Option<&str> {
        self.name.strip_prefix("cancel-")
    }

    fn named(dir: &Path, name: String) -> Self {
        Self {
            dir: dir.to_owned(),
            name,
            option: None,
        }
    }

    /// `None` when another claim was first: the caller then sends nothing and writes nothing.
    pub fn claim(&self, winner: Winner) -> Result<Option<Claimed>> {
        let (source, option) = match winner {
            Winner::Owner => (Source::Owner, self.intended()?.option),
            Winner::Pane { option } => (Source::Pane, Some(option.to_owned())),
            Winner::Cancel => (Source::Cancel, None),
            Winner::Agent => (Source::Agent, None),
        };
        let claim = Claim {
            source,
            option: option.clone(),
            pid: i64::from(std::process::id()),
            at: now_ms(),
        };
        Ok(self.publish("claim", &claim)?.then(|| Claimed {
            operation: self.clone(),
            source,
            option,
        }))
    }

    /// Whether another pane than `block` was asked, which can have the same conversation open.
    pub fn is_for_another(&self, block: Option<&str>) -> Result<bool> {
        let asked = self.intended()?.block;
        Ok(asked.is_some() && asked.as_deref() != block)
    }

    fn intended(&self) -> Result<Intent> {
        self.read("intent")
            .with_context(|| format!("no intent for {}", self.name))?
    }
}

impl Claimed {
    /// Ends an operation whose request is not presented, or whose turn does not run, any more.
    pub fn over(self) -> Result<()> {
        let reason = if self.operation.cancelled_turn().is_some() {
            "not_running"
        } else {
            "not_pending"
        };
        self.done(Outcome::Closed, Some(reason))
    }

    pub fn done(self, outcome: Outcome, reason: Option<&str>) -> Result<()> {
        let done = Done {
            outcome,
            reason: reason.map(str::to_owned),
        };
        self.operation.publish("done", &done)?;
        Ok(())
    }
}

/// Closes what the conversation's last process was asked and never took up, when another resumes the
/// conversation: the turn or the request it names is over.
pub fn close_left(runtime: Runtime, state_dir: &Path, native_id: &str) -> Result<()> {
    let dir = runtime.control_dir(state_dir, native_id);
    if !dir.exists() {
        return Ok(());
    }
    for operation in unclaimed(&dir)? {
        let Some(claimed) = operation.claim(Winner::Owner)? else {
            continue;
        };
        if operation.cancelled_turn().is_some() {
            claimed.done(Outcome::Closed, Some("turn_cut_off"))?;
        } else {
            claimed.over()?;
        }
    }
    Ok(())
}

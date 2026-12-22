//! A conversation's control directory, through which a task's owner answers a request its worker
//! waits on or cancels its worker's turn. An operation, one request's answer or one turn's cancel,
//! has at most three files, each published whole by one writer and never changed after: whoever
//! asks for it writes `intent`, the owner's command or, for a cancel in the pane, the integration;
//! whoever is about to resolve the request or stop the turn writes `claim`, and that same writer
//! writes `done` once it knows the effect. The files outlive every process that wrote them, so an
//! operation that has a claim is never sent again, and one whose claimant is gone stays unknown.

mod claim;
pub use claim::{Claimed, Winner, close_left, unclaimed};
#[cfg(test)]
pub(crate) mod tests;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::InputRequest;
use super::input_request::Source;
use super::{Runtime, Target, claude, inbox};
use crate::proc;
use crate::store::{create_private_dir, now_ms};

#[derive(Clone, Copy)]
pub enum Control<'a> {
    Cancel { turn: &'a str },
    Answer { request: &'a str, option: &'a str },
}

impl Control<'_> {
    /// What an integration lists in its report's `controls` when it handles this control.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Cancel { .. } => "cancel",
            Self::Answer { .. } => "answer",
        }
    }
}

impl Runtime {
    pub fn control_dir(self, state_dir: &Path, native_id: &str) -> PathBuf {
        inbox::dir(&state_dir.join(self.as_str()).join("control"), native_id)
    }

    /// The request the conversation waits on, asked of a runtime whose integration cannot record it.
    /// None has to be asked yet.
    pub fn input_request(self, _: &Target) -> Result<Option<InputRequest>> {
        match self {
            Self::Claude | Self::Codex | Self::Pi | Self::Omp | Self::OpenCode | Self::Acp => {
                Ok(None)
            }
        }
    }

    /// Called once the control's intent is published and while nothing has claimed it. An integration
    /// that watches its conversation's control directory claims there itself, and nothing is sent from
    /// here; for one that does not, this claims and sends the control, and waits until `until` for
    /// what shows how it ended. An error means nothing was sent.
    pub fn control(
        self,
        target: &Target,
        state_dir: &Path,
        control: &Control,
        until: Instant,
    ) -> Result<()> {
        match (self, control) {
            (Self::Claude, Control::Cancel { turn }) => {
                claude::cancel(target, state_dir, turn, until)
            }
            _ => Ok(()),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Intent {
    #[serde(skip_serializing_if = "Option::is_none")]
    option: Option<String>,
    at: i64,
}

#[derive(Serialize, Deserialize)]
struct Claim {
    source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    option: Option<String>,
    pid: i64,
    at: i64,
}

#[derive(Serialize, Deserialize)]
struct Done {
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Selected,
    Cancelled,
    Completed,
    Closed,
}

/// What the owner's command prints about an operation.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    Confirmed {
        outcome: Outcome,
    },
    Closed {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        by: Option<Source>,
        #[serde(skip_serializing_if = "Option::is_none")]
        answered_option: Option<String>,
    },
    Claimed,
    Pending,
    Unknown,
    Unsupported {
        reason: String,
    },
}

impl State {
    pub fn closed(reason: &str) -> Self {
        Self::Closed {
            reason: Some(reason.to_owned()),
            by: None,
            answered_option: None,
        }
    }
}

pub struct Look {
    pub state: State,
    /// Nothing more is expected. `Unknown` for a claimant that cannot be seen is not settled: an
    /// agent's sandbox hides one that still works.
    pub settled: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Operation {
    dir: PathBuf,
    name: String,
    /// The option the owner chose, for an answer.
    option: Option<String>,
}

impl Operation {
    /// `None` when the turn's or the request's reference cannot name a file, so that no operation on
    /// it can exist.
    pub fn new(
        runtime: Runtime,
        state_dir: &Path,
        native_id: &str,
        control: &Control,
    ) -> Option<Self> {
        let (reference, option) = match control {
            Control::Cancel { turn } => (turn, None),
            Control::Answer { request, option } => (request, Some((*option).to_owned())),
        };
        // A Codex request's reference is `TURN.REQUEST`; no turn's holds a dot.
        let dots = matches!(control, Control::Answer { .. });
        let named = (1..=64).contains(&reference.len())
            && reference.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') || (dots && b == b'.')
            });
        named.then(|| Self {
            dir: runtime.control_dir(state_dir, native_id),
            name: format!("{}-{reference}", control.name()),
            option,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.join(format!("{}.{file}", self.name))
    }

    /// An intent that cannot be read is still one.
    pub fn has_intent(&self) -> bool {
        self.path("intent").exists()
    }

    /// Publishes the intent, unless the operation has files already. An answer fails when the owner
    /// chose another option before.
    pub fn intend(&self) -> Result<()> {
        if self.look()?.is_none() {
            let intent = Intent {
                option: self.option.clone(),
                at: now_ms(),
            };
            self.publish("intent", &intent)?;
        }
        match self.read::<Intent>("intent") {
            Some(Ok(first)) => self.same_option(first.option.as_deref()),
            _ => Ok(()),
        }
    }

    fn same_option(&self, first: Option<&str>) -> Result<()> {
        if let Some(first) = first
            && self.option.as_deref() != Some(first)
        {
            bail!("the request was already answered with the option {first}");
        }
        Ok(())
    }

    /// The operation's state by its files; `None` when it has none. An error when the owner's claim
    /// holds another option than this answer's, whatever the intent says or is.
    pub fn look(&self) -> Result<Option<Look>> {
        let look = |state, settled| Ok(Some(Look { state, settled }));
        let mut done = self.read::<Done>("done");
        // Linked before `done`, so it is there whenever `done` was.
        let Some(claim) = self.read::<Claim>("claim") else {
            return match (done, self.read::<Intent>("intent")) {
                (None, None) => Ok(None),
                (None, Some(Ok(_))) => look(State::Pending, false),
                _ => look(State::Unknown, true),
            };
        };
        let Ok(claim) = claim else {
            return look(State::Unknown, true);
        };
        if claim.source == Source::Owner {
            self.same_option(claim.option.as_deref())?;
        }
        let runs = runs(&claim);
        if done.is_none() && !runs {
            // It may have written `done` and exited between the two reads.
            done = self.read("done");
        }
        match done {
            Some(Ok(Done {
                outcome: Outcome::Closed,
                reason,
            })) => look(
                State::Closed {
                    reason,
                    by: None,
                    answered_option: None,
                },
                true,
            ),
            Some(Err(_)) => look(State::Unknown, true),
            // Whoever answered the request, the owner did not, and never will.
            _ if claim.source != Source::Owner => look(
                State::Closed {
                    reason: Some("answered_by".to_owned()),
                    by: Some(claim.source),
                    answered_option: claim.option,
                },
                true,
            ),
            Some(Ok(Done {
                outcome: Outcome::Completed,
                ..
            })) => look(State::closed("turn_completed"), true),
            // The owner is told that an option won only by the claim that names it.
            Some(Ok(_)) if claim.option != self.option => look(State::Unknown, true),
            Some(Ok(done)) => look(
                State::Confirmed {
                    outcome: done.outcome,
                },
                true,
            ),
            // A command that claims the operation itself writes `done` before it looks, if at all.
            None if runs => look(State::Claimed, claim.pid == i64::from(std::process::id())),
            None => look(State::Unknown, false),
        }
    }

    /// `None` when the file does not exist.
    fn read<T: DeserializeOwned>(&self, file: &str) -> Option<Result<T>> {
        match std::fs::read(self.path(file)) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(Into::into)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(Err(e.into())),
        }
    }

    /// Gives the name to a whole, synced file, or leaves the file that has it already and returns
    /// false. Either way the name is on disk when this returns.
    fn publish(&self, file: &str, content: &impl Serialize) -> Result<bool> {
        create_private_dir(&self.dir)?;
        let path = self.path(file);
        let written = || -> Result<bool> {
            let mut temporary = tempfile::NamedTempFile::with_prefix_in(".", &self.dir)?;
            temporary.write_all(&serde_json::to_vec(content)?)?;
            temporary.as_file().sync_all()?;
            let published = match temporary.persist_noclobber(&path) {
                Ok(_) => true,
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(e) => return Err(e.error.into()),
            };
            std::fs::File::open(&self.dir)?.sync_all()?;
            Ok(published)
        };
        written().with_context(|| format!("failed to write `{}`", path.display()))
    }
}

/// Whether the claimant still runs. A process that took over its ID started after the claim. A claim
/// later than now shows that the clock was set back since, so that times no longer tell them apart.
fn runs(claim: &Claim) -> bool {
    proc::started(claim.pid).is_some_and(|started| started <= claim.at && claim.at <= now_ms())
}

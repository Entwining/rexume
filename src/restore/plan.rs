use std::fmt;
use std::path::Path;
use std::str::FromStr;

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::runtime::{self, Runtime, Turn};
use crate::store::{Store, new_id, now_ms};
use crate::task;
use last_use::candidate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Shell,
    Agent,
    Continue,
}

impl Start {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Agent => "agent",
            Self::Continue => "continue",
        }
    }

    pub fn runs_conversation(self) -> bool {
        matches!(self, Self::Agent | Self::Continue)
    }
}

impl FromStr for Start {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        Ok(match text {
            "shell" => Self::Shell,
            "agent" => Self::Agent,
            "continue" => Self::Continue,
            _ => bail!("unknown start {text}"),
        })
    }
}

impl fmt::Display for Start {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Plan {
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    pub prompt: Option<String>,
    pub transcript: Option<String>,
    #[serde(default)]
    pub record_length: Option<u64>,
    /// The cut-off turn the prompt continues, when its record names it.
    #[serde(default)]
    pub turn: Option<String>,
    pub reason: String,
}

impl Plan {
    /// Why the plan's prompt must not be sent, by what the conversation's files show now: a prompt
    /// since what the plan read, whoever typed it, the cut-off turn's end, or a veto.
    pub fn continuation_withheld(
        &self,
        runtime: Runtime,
        state_dir: &Path,
        native_id: &str,
        record: Option<&Path>,
    ) -> Option<&'static str> {
        let untouched = record.filter(|record| {
            matches!(
                runtime::last_turn(runtime, record, self.record_length.unwrap_or(0)),
                Ok(Some(Turn::None))
            )
        });
        let Some(record) = untouched else {
            return Some("the conversation's record shows a prompt or a turn's end since the plan");
        };
        runtime::continuation_vetoed(runtime, state_dir, native_id, record, self.turn.as_deref())
    }
}

pub fn plan(
    store: &mut Store,
    instance: &str,
    block: &str,
    session_label: Option<&str>,
) -> Result<Option<String>> {
    // Before the record is read, so a report that arrives meanwhile counts as after the plan.
    let planned_at = now_ms();
    let mut candidate = candidate(store.conn(), store.dir(), instance, block)?;
    let tx = store.write()?;
    // A takeover can finish while we read the record. Check it under the plan's write lock.
    let (planned, taken_over): (bool, bool) = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM restore WHERE instance_id = ?1 AND block_lineage = ?2),
                EXISTS (SELECT 1 FROM block WHERE lineage = ?2 AND reopened_elsewhere = 1)",
        params![instance, block],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if planned {
        return Ok(None);
    }
    if taken_over && candidate.start == Start::Continue {
        candidate.start = Start::Agent;
        candidate.plan.prompt = None;
        candidate.plan.record_length = None;
        candidate.plan.turn = None;
        candidate.plan.reason = "the conversation ran in another pane since".into();
    }
    let mut reason = candidate.plan.reason.clone();
    let mut id = None;
    if let Some((runtime, native_id)) = &candidate.conversation {
        let new = new_id();
        // A `continue` plan replaces an `agent` plan another pane of the conversation made first,
        // so the cut-off turn continues in the pane it ran in.
        let planned: Option<String> = tx
            .query_row(
                "INSERT INTO restore (id, instance_id, block_lineage, session_label, start, runtime,
                   native_id, plan, state, created_at)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'planned', ?9)
                 ON CONFLICT (instance_id, runtime, native_id) DO UPDATE SET
                   block_lineage = excluded.block_lineage, session_label = excluded.session_label,
                   start = excluded.start, plan = excluded.plan, created_at = excluded.created_at
                 WHERE restore.state = 'planned' AND restore.start = 'agent'
                   AND excluded.start = 'continue'
                 RETURNING id",
                params![
                    new,
                    instance,
                    block,
                    session_label,
                    candidate.start.as_str(),
                    runtime.as_str(),
                    native_id,
                    serde_json::to_string(&candidate.plan)?,
                    planned_at
                ],
                |row| row.get(0),
            )
            .optional()?;
        match planned {
            Some(planned) => {
                if planned != new {
                    reason += "; the plan moves here from a pane that showed the conversation idle";
                }
                id = Some(planned);
            }
            None => reason = "another pane reopens this conversation".into(),
        }
    }
    // When another pane reopens the conversation, this pane's open rounds go on from its record;
    // those of a conversation that reported from the pane on this instance go on too.
    if !candidate.reopens {
        task::end_left_to_server(&tx, instance, block)?;
    }
    let start = if id.is_some() {
        candidate.start
    } else {
        Start::Shell
    };
    tx.commit()?;
    log::info!("pane {block}: {start}: {reason}");
    Ok(id)
}

mod last_use;
#[cfg(test)]
mod tests;

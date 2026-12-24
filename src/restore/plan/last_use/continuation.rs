use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

use super::super::{Plan, Start};
use super::{LastSeen, Occupant, because};
use crate::runtime::{self, Turn};
use crate::{report, task};

/// With `works_after_end`, a server stop between completion and its status update can cause an
/// extra continuation prompt.
pub(super) fn continuation(
    conn: &Connection,
    state_dir: &Path,
    block: &str,
    occupant: &Occupant,
    seen: &LastSeen,
) -> Result<(Start, Plan)> {
    let agent = |reason: &str| Ok((Start::Agent, because(reason)));
    let stopped = conn.query_row(
        "SELECT end_reason IS 'server_gone' FROM epoch WHERE instance_id = ?1 ORDER BY id DESC LIMIT 1",
        [&seen.instance_id],
        |row| row.get::<_, bool>(0),
    ).optional()?;
    if stopped != Some(true) {
        return agent("the server's end was not observed");
    }
    if seen.missing {
        return agent("the pane was missing when the server stopped");
    }
    if occupant.runtime.resumes_turns() {
        return agent("the runtime goes on with a cut-off turn itself");
    }
    if task::is_run(conn, block, &seen.instance_id, occupant.pid)? {
        return agent("the conversation was a non-interactive run");
    }
    let same_process = seen.status_pid == Some(occupant.pid)
        && (occupant.pid_name.is_none() || seen.status_name == occupant.pid_name);
    if !same_process {
        return agent("the last status came from another process");
    }
    match seen.status.as_deref() {
        Some("working") => {}
        Some("blocked") => return agent("the conversation was waiting for the user"),
        other => return agent(&format!("the last status was {}", other.unwrap_or("none"))),
    }
    let Some(record) = &occupant.record else {
        return agent("no conversation record to check");
    };
    let length = match report::record_length(record) {
        Ok(length) => length,
        Err(e) => return agent(&format!("the record could not be read: {e:#}")),
    };
    // No process is named: `occupant.pid` may be the login shell Rex resumed the agent through, and
    // the `working` status already ties the turn to this pane.
    let cut_by_signal = || -> Result<bool> {
        let at = occupant
            .runtime
            .killed_at(state_dir, &occupant.conversation, None)?;
        Ok(at.is_some_and(|at| at >= seen.status_at.unwrap_or(0)))
    };
    let (last, turn) = match runtime::last_opened(occupant.runtime, record, 0) {
        Ok(Some(last)) => last,
        Ok(None) => return agent("the record has a line that is not JSON"),
        Err(e) => return agent(&format!("the record could not be read: {e:#}")),
    };
    let reason = match last {
        Turn::Open { .. } => "the server's end cut off a running turn",
        Turn::Completed { .. } if occupant.runtime.works_after_end() => {
            "the server's end cut off work that went on after the turn's end"
        }
        // A runtime the terminal's hangup ends can record the turn it was running as cancelled on
        // its way out, as Pi does. A cancel by the user ends the `working` status instead. A
        // task takes its worker's cancelled turn as it is, so the task's owner decides what follows.
        Turn::Cancelled if cut_by_signal()? => {
            let c = &occupant.conversation;
            if task::is_worker(conn, block, occupant.runtime, &c.native_id)? {
                return agent(
                    "the signal that ended the turn cancelled it, and its task's owner decides \
                     what follows",
                );
            }
            "the server's end cut off a running turn, which the signal that ended it cancelled"
        }
        last => return agent(last.describe()),
    };
    let c = &occupant.conversation;
    if let Some(veto) = runtime::continuation_vetoed(
        occupant.runtime,
        state_dir,
        &c.native_id,
        record,
        turn.as_deref(),
    ) {
        return agent(veto);
    }
    let plan = Plan {
        record_length: Some(length),
        turn,
        ..because(reason)
    };
    Ok((Start::Continue, plan))
}

use std::path::Path;

use anyhow::Result;

use super::control::{Control, Operation};
use super::{Runtime, Taken, Tracker};

pub fn continuation_prompt(instance: &str, block: &str, tasks: &[String]) -> String {
    let mut prompt = format!(
        "[rexume {instance}/{block}] The Rex terminal server stopped while your previous turn was still \
         running, so that turn was cut off. First check whether the last actions you started took \
         effect, then continue the unfinished work. Do not repeat steps that already completed."
    );
    if !tasks.is_empty() {
        prompt.push_str(" Your worker rounds not yet acknowledged, as of the restore:");
        for task in tasks {
            prompt.push_str("\n- ");
            prompt.push_str(task);
        }
    }
    prompt
}

/// A continuation prompt's token holds a `/`, which no notice or request ID, a UUID, does.
pub(super) fn is_continuation(token: &str) -> bool {
    token.contains('/')
}

/// Why the cut-off turn `turn` must not be continued, whatever else says it is due: a cancel was
/// requested for it, or it waits on a request, which the last status can miss when the server
/// stopped right after the request was recorded. The cancel's intent is the evidence, claimed or
/// not: it is on disk before anything acts on it, and says nothing about whether the work stopped.
pub fn continuation_vetoed(
    runtime: Runtime,
    state_dir: &Path,
    native_id: &str,
    record: &Path,
    turn: Option<&str>,
) -> Option<&'static str> {
    let cancelled = turn.is_some_and(|turn| {
        Operation::new(runtime, state_dir, native_id, &Control::Cancel { turn })
            .is_some_and(|cancel| cancel.has_intent())
    });
    if cancelled {
        return Some("a cancel was requested for the turn the server's end cut off");
    }
    // Only a record Rexume keeps holds requests.
    if !runtime.owns_record() {
        return None;
    }
    match waits_on_request(runtime, record) {
        Ok(false) => None,
        Ok(true) => Some("the turn the server's end cut off was waiting on a request"),
        Err(_) => Some("the record could not be read"),
    }
}

fn waits_on_request(runtime: Runtime, record: &Path) -> Result<bool> {
    let mut tracker = Tracker::new(runtime, record, 0, Taken::default(), None);
    tracker.update()?;
    Ok(tracker.pending_request().is_some())
}

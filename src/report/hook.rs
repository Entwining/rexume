use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use crate::runtime::{claude, is_continuation};
use crate::{proc, task};

pub(super) fn record(dir: &Path, block: &str, session: &str, event: &Value) -> Result<()> {
    claude::append(dir, session, event)?;
    // Keep the prompt even if the read fails. Claude Code can resubmit a rejected prompt.
    if let Some(token) = event["token"].as_str()
        && !is_continuation(token)
        && let Some(id) = token
            .strip_prefix("[rexume ")
            .and_then(|t| t.strip_suffix(']'))
        && let Some(pid) = proc::program_above(std::process::id())
        && task::ended_block(dir, block, session, pid, id).unwrap_or(false)
    {
        let context = format!(
            "The block in {token}'s report has ended. Skip the check for that notice alone. \
             Handle any other notice separately."
        );
        println!(
            "{}",
            json!({"hookSpecificOutput":{
                "hookEventName":"UserPromptSubmit", "additionalContext":context
            }})
        );
    }
    Ok(())
}

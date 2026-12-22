//! `rexume claude-permission`, which the plugin starts for a permission request of the pane's main
//! conversation and keeps until Claude Code settled it: it shows the request to the owner of the
//! conversation's task through the turn record and takes the owner's answer from the control
//! directory.
//!
//! The plugin writes lines to its input: the `PermissionRequest` hook's input; `shown` once Claude
//! Code draws the dialog, which it does for one request at a time, followed by a space and the
//! reason when auto mode's safety check refused the call; then how the request ended, as the
//! `decision` and the `source` of Claude Code's `tool_decision` event, `cancel` when the owner
//! cancels the turn, `other` when another hook decided, or `over` when the turn ended without a
//! decision. The owner's answer goes to its output as the hook's result. A session keeps the plugin
//! it loaded while an upgrade replaces this program, so the lines keep their meaning. An input that
//! ends before the last of them means that Claude Code is gone; the request is then left waiting in
//! the record, where a restore finds what the turn was waiting for.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::append;
use crate::event::{Queue, Token};
use crate::rex::require_str;
use crate::runtime::Runtime;
use crate::runtime::control::{Claimed, Operation, Outcome, Winner};
use crate::store::{create_private_dir, new_id};

const ALLOW: &str = "allow";
const DENY: &str = "deny";

const INPUT: Token = 0;
const CONTROL: Token = 1;

pub fn run(state_dir: &Path) -> Result<()> {
    let input = std::io::stdin().as_fd().try_clone_to_owned()?;
    present(state_dir, input.into(), &mut std::io::stdout())
}

fn present(state_dir: &Path, input: File, out: &mut impl Write) -> Result<()> {
    let mut queue = Queue::new()?;
    queue.read(input.as_fd(), INPUT)?;
    let mut input = BufReader::new(input);
    let Some(asked) = line(&mut input)? else {
        return Ok(());
    };
    // A request that ends before its dialog is drawn was never there for the owner.
    let shown = line(&mut input)?;
    let Some(refusal) = shown.as_deref().and_then(|line| line.strip_prefix("shown")) else {
        return Ok(());
    };
    let asked: Value = serde_json::from_str(&asked).context("failed to parse the hook input")?;
    let native_id = require_str(&asked, "/session_id")?;
    let id = new_id();
    let operation = Operation::answer_to(&Runtime::Claude.control_dir(state_dir, &native_id), &id);
    create_private_dir(operation.dir())?;
    queue.file(operation.dir(), CONTROL)?;
    append(state_dir, &native_id, &request(&asked, refusal.trim(), &id))?;
    let mut owners = None;
    // The queue tells nothing of a line the reader holds already.
    while input.buffer().is_empty() {
        if queue.wait(None)?.iter().any(|fired| fired.token == INPUT) {
            break;
        }
        if owners.is_none() && operation.has_intent() {
            owners = operation.claim(Winner::Owner)?;
            if let Some(option) = owners.as_ref().and_then(|owners| owners.option.as_deref()) {
                writeln!(out, "{}", result(option))?;
                out.flush()?;
            }
        }
    }
    let Some(ended) = line(&mut input)? else {
        return Ok(());
    };
    let mut end = settle(&operation, owners, &ended)?;
    end["event"] = "permission_end".into();
    end["id"] = id.into();
    append(state_dir, &native_id, &end)
}

fn line(input: &mut impl BufRead) -> Result<Option<String>> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(line.strip_suffix('\n').map(str::to_owned))
}

/// What the owner is shown, with auto mode's `refusal` of the call unless that is empty;
/// `src/store/schema.sql` gives the bounds.
fn request(asked: &Value, refusal: &str, id: &str) -> Value {
    let text = |pointer| asked.pointer(pointer).and_then(Value::as_str);
    let tool = text("/tool_name").unwrap_or("a tool");
    let description = text("/tool_input/description").map_or(String::new(), |d| format!(": {d}"));
    let title = if refusal.is_empty() {
        format!("{tool}{description}")
    } else {
        // A model wrote the reason: it cannot close the parentheses, and it is cut first.
        let flagged =
            |why: &str| format!("{tool} (auto mode flagged this call: {why}){description}");
        let refusal = refusal.replace('(', "[").replace(')', "]");
        let room = 256_usize.saturating_sub(flagged("").len());
        flagged(&refusal[..refusal.floor_char_boundary(room)])
    };
    let input = match (tool, text("/tool_input/command")) {
        ("Bash", Some(command)) => command.to_owned(),
        _ => asked["tool_input"].to_string(),
    };
    let preview = &input[..input.floor_char_boundary(4096)];
    let mut request = json!({
        "event": "permission",
        "id": id,
        "title": title[..title.floor_char_boundary(256)],
        "input_preview": preview,
        "options": [
            { "id": ALLOW, "name": "Allow once", "kind": "allow_once" },
            { "id": DENY, "name": "Deny", "kind": "reject_once" },
        ],
    });
    if preview.len() < input.len() {
        request["truncated"] = true.into();
    }
    request
}

fn result(option: &str) -> Value {
    let decision = match option {
        ALLOW => json!({ "behavior": "allow" }),
        _ => json!({ "behavior": "deny", "message": "The agent that owns this task denied it." }),
    };
    json!({ "decision": decision })
}

/// Writes how the operation ended for the owner's command, and returns what the record keeps of it.
/// The request is claimed whoever ended it, so that an owner who answers late learns that it no
/// longer waits.
fn settle(operation: &Operation, owners: Option<Claimed>, ended: &str) -> Result<Value> {
    let (decision, source) = ended.split_once(' ').unwrap_or((ended, ""));
    let option = match decision {
        "accept" => Some(ALLOW),
        "reject" => Some(DENY),
        _ => None,
    };
    let selected = |by: &str| json!({ "outcome": "selected", "option": option, "by": by });
    let (winner, outcome, end) = match (source, option) {
        ("hook", Some(_)) if owners.as_ref().and_then(|o| o.option.as_deref()) == option => {
            (Winner::Owner, Outcome::Selected, selected("owner"))
        }
        ("user_temporary" | "user_permanent" | "user_reject", Some(option)) => {
            (Winner::Pane { option }, Outcome::Selected, selected("pane"))
        }
        _ if ended == "cancel" => {
            let end = json!({ "outcome": "cancelled", "by": "cancel" });
            (Winner::Cancel, Outcome::Cancelled, end)
        }
        _ => (Winner::Agent, Outcome::Closed, json!({})),
    };
    // Any other end, such as a source a later Claude Code adds, tells nothing of an owner's answer.
    let decided = match source {
        "hook" | "user_temporary" | "user_permanent" | "user_reject" | "user_abort" | "config" => {
            option.is_some()
        }
        _ => matches!(ended, "cancel" | "other"),
    };
    match owners {
        Some(_) if !decided => {}
        Some(owners) if matches!(winner, Winner::Owner) => owners.done(outcome, None)?,
        Some(owners) => owners.over()?,
        None => {
            if let Some(claimed) = operation.claim(winner)? {
                match outcome {
                    Outcome::Closed => claimed.over()?,
                    outcome => claimed.done(outcome, None)?,
                }
            }
        }
    }
    Ok(end)
}

#[cfg(test)]
mod tests;

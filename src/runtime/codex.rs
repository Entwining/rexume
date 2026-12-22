use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Conversation, Lines, Sealed, Sent, Span, Target, Turn, text_at};

/// Codex 0.172.0 restores the model and effort its record last applied, but an older `codex resume`
/// takes the configured defaults, and which version began restoring them is unknown, so they are
/// passed on the command line.
pub fn resume_argv(c: &Conversation) -> Vec<String> {
    let mut argv = vec!["codex".to_owned(), "resume".to_owned(), c.native_id.clone()];
    if let Some(model) = c.setting("model") {
        argv.extend(["-m".to_owned(), model.to_owned()]);
    }
    if let Some(effort) = c.setting("effort") {
        argv.extend([
            "-c".to_owned(),
            format!("model_reasoning_effort=\"{effort}\""),
        ]);
    }
    argv
}

/// Codex records the model and effort in `thread_settings_applied` whenever a session starts,
/// resumes, or changes them; the session-start hook carries no effort.
pub fn settings(path: &Path, conversation: &mut Conversation) -> Result<()> {
    for record in Lines::new(path, 0).read()? {
        let record = record?;
        if record.pointer("/payload/type").and_then(Value::as_str)
            != Some("thread_settings_applied")
        {
            continue;
        }
        for (field, key) in [("model", "model"), ("reasoning_effort", "effort")] {
            if let Some(value) = record.pointer(&format!("/payload/thread_settings/{field}")) {
                conversation.settings.insert(key.to_owned(), value.clone());
            }
        }
    }
    Ok(())
}

pub fn send(target: &Target, text: &str) -> Result<Sent> {
    let child = Command::new("codex")
        .args(["queue", "--thread", target.native_id, "--message", text])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start `codex`")?;
    let output = match child.wait_with_output() {
        Ok(output) => output,
        Err(e) => {
            return Ok(Sent::Unknown(format!(
                "`codex queue` ran but its output could not be read: {e}"
            )));
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(if !output.status.success() {
        Sent::Unknown(format!(
            "`codex queue` exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    } else if stdout.starts_with("Queued message") {
        Sent::Accepted(stdout)
    } else {
        Sent::Unknown(format!(
            "`codex queue` did not confirm the message: {stdout}"
        ))
    })
}

/// Only completed cards count. A reply or turn boundary in the same read cancels the hint.
/// A skipped card may leave no record at all.
pub fn asked(lines: &mut Lines, thread: &str) -> Result<bool> {
    let batch = lines.read()?;
    anyhow::ensure!(!batch.restarted, "Codex replaced or cut its record");
    let mut question = false;
    for record in batch {
        let record = record?;
        if record["type"] != "event_msg" {
            continue;
        }
        let payload = &record["payload"];
        let item = &payload["item"];
        let present = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
        match payload["type"].as_str() {
            Some("task_started" | "task_complete" | "turn_aborted") => question = false,
            Some("item_completed") if payload["thread_id"] == thread => {
                if item["type"] == "UserMessage" {
                    question = false;
                } else if item["type"] == "AgentMessage"
                    && item["delivery"] == "async"
                    && present(&payload["turn_id"])
                    && present(&item["id"])
                    && item["questions"]
                        .as_array()
                        .is_some_and(|qs| !qs.is_empty() && qs.iter().all(|q| present(&q["title"])))
                {
                    question = true;
                }
            }
            _ => {}
        }
    }
    Ok(question)
}

pub fn received(record: &Value) -> bool {
    record.get("type").and_then(Value::as_str) == Some("response_item")
        && record.pointer("/payload/role").and_then(Value::as_str) == Some("user")
}

/// A turn the terminal's end cut off, a graceful server stop included, records neither
/// `task_complete` nor `turn_aborted`.
#[derive(Default)]
pub struct Parser {
    turn: Option<Turn>,
    open: Option<u64>,
}

impl Parser {
    pub fn feed(&mut self, record: &Value, span: Span, sealed: &mut Vec<Sealed>) {
        if record.get("type").and_then(Value::as_str) != Some("event_msg") {
            return;
        }
        let Some(payload) = record.get("payload") else {
            return;
        };
        let ended = match payload.get("type").and_then(Value::as_str) {
            Some("task_started") => {
                let reference = payload.get("turn_id").and_then(Value::as_str);
                self.turn = Some(Turn::Open {
                    reference: reference.map(str::to_owned),
                });
                self.open = Some(span.start);
                return;
            }
            // Codex ends a failed turn with `task_complete` too.
            Some("task_complete") if payload.get("error").is_some_and(Value::is_object) => {
                Turn::Failed {
                    text: text_at(payload, "/error/message"),
                }
            }
            Some("task_complete") => Turn::Completed {
                reference: text_at(payload, "/turn_id"),
                text: text_at(payload, "/last_agent_message"),
            },
            Some("turn_aborted") => {
                if payload.get("reason").and_then(Value::as_str) == Some("interrupted") {
                    Turn::Cancelled
                } else {
                    Turn::Failed {
                        text: text_at(payload, "/reason"),
                    }
                }
            }
            _ => return,
        };
        self.turn = Some(ended.clone());
        sealed.push(Sealed {
            turn: ended,
            span: Span {
                start: self.open.take().unwrap_or(span.start),
                end: span.end,
            },
            took: Vec::new(),
            answered: true,
        });
    }

    pub fn turn(&self) -> Turn {
        self.turn.clone().unwrap_or(Turn::None)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::super::tests::{settings, transcript};
    use super::super::{Runtime, last_turn, token};
    use super::*;

    #[test]
    fn only_new_complete_questions_in_the_workers_thread_count() -> Result<()> {
        let card = r#"{"type":"event_msg","payload":{"type":"item_completed","thread_id":"w","turn_id":"t","item":{"type":"AgentMessage","id":"q","delivery":"async","questions":[{"title":"Order?"}]}}}"#;
        let reply = r#"{"type":"event_msg","payload":{"type":"item_completed","thread_id":"w","item":{"type":"UserMessage"}}}"#;
        let end = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
        let question = |rows: &[&str]| asked(&mut Lines::new(transcript(rows).path(), 0), "w");
        assert!(question(&[card])?);
        assert!(!question(&[card, reply])?);
        assert!(!question(&[card, end])?);
        for invalid in [
            card.replace("async", "sync"),
            card.replace("Order?", ""),
            card.replace("item_completed", "item_started"),
            card.replace("\"w\"", "\"other\""),
        ] {
            assert!(!question(&[&invalid])?);
        }
        let mut file = transcript(&[]);
        let mut lines = Lines::new(file.path(), 0);
        write!(file, "{card}")?;
        assert!(!asked(&mut lines, "w")?);
        writeln!(file)?;
        assert!(asked(&mut lines, "w")?);
        assert!(!asked(&mut lines, "w")?);
        Ok(())
    }

    #[test]
    fn turn_states_follow_the_records() -> Result<()> {
        let started = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#;
        let reasoning = r#"{"type":"response_item","payload":{"type":"reasoning"}}"#;
        let complete = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"ok"}}"#;
        let failed = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":null,"error":{"message":"stream disconnected","codex_error_info":"other"}}}"#;
        let aborted = r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"t1","reason":"interrupted"}}"#;
        let turn = |lines: &[&str]| last_turn(Runtime::Codex, transcript(lines).path(), 0);
        let open = Turn::Open {
            reference: Some("t1".into()),
        };
        assert_eq!(turn(&[started, reasoning])?, Some(open));
        assert_eq!(
            turn(&[started, complete])?,
            Some(Turn::Completed {
                reference: "t1".into(),
                text: "ok".into()
            })
        );
        assert_eq!(
            turn(&[started, failed])?,
            Some(Turn::Failed {
                text: "stream disconnected".into()
            })
        );
        assert_eq!(turn(&[started, aborted])?, Some(Turn::Cancelled));
        Ok(())
    }

    fn applied(effort: &str) -> String {
        format!(
            r#"{{"type":"event_msg","payload":{{"type":"thread_settings_applied","thread_settings":{{"model":"gpt-6.1-sol","reasoning_effort":"{effort}"}}}}}}"#
        )
    }

    #[test]
    fn the_last_applied_settings_win_over_the_reported_ones() -> Result<()> {
        let mut rollout = transcript(&[&applied("low")]);
        let reported = Conversation {
            native_id: "thread".into(),
            transcript: Some(rollout.path().to_string_lossy().into_owned()),
            settings: settings(&[("model", "gpt-6.1-sol")]),
        };
        let mut c = reported.clone();
        Runtime::Codex.settings(&mut c)?;
        assert_eq!(
            Runtime::Codex.resume_argv(&c),
            [
                "codex",
                "resume",
                "thread",
                "-m",
                "gpt-6.1-sol",
                "-c",
                r#"model_reasoning_effort="low""#
            ]
        );
        writeln!(rollout, "{}", applied("medium"))?;
        rollout.flush()?;
        let mut c = reported;
        Runtime::Codex.settings(&mut c)?;
        assert_eq!(c.setting("effort"), Some("medium"));
        Ok(())
    }

    #[test]
    fn the_largest_message_starts_a_process_as_one_argument() -> Result<()> {
        let text = "x".repeat(usize::try_from(crate::task::MESSAGE_LIMIT)?);
        let message = format!("{} {text}", token(&uuid::Uuid::now_v7().to_string()));
        assert!(Command::new("true").arg(message).status()?.success());
        Ok(())
    }
}

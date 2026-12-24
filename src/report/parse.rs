use crate::runtime::{Runtime, claude, pi};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Own,
    Inner,
    Unmarked,
}

pub struct Report {
    pub native_id: String,
    pub role: Role,
    pub transcript: Option<String>,
    pub resumable: bool,
    /// A JSON merge patch (RFC 7396) over the recorded settings.
    pub settings: Map<String, Value>,
    /// Measured by the Pi and omp extensions and the OpenCode plugin, whose session goes on while the
    /// report runs; a Claude Code or Codex hook holds the session until the report ends, so the
    /// report measures it.
    pub record_length: Option<u64>,
}

pub fn parse(runtime: Runtime, input: &Value) -> Result<Report> {
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    // Sessions the agent runs inside its own process pass the foreground check, so the runtime's
    // marks decide. Claude Code marks a subagent's or in-process teammate's start with `agent_id`;
    // a session started with `--agent` carries only `agent_type`. Codex records every interactive
    // conversation, and none of its guardian reviews or side conversations, nor an ephemeral
    // `codex exec` run. Pi runs the pane's interactive session in `tui` mode, and an SDK session an
    // extension creates starts in `print` mode, as `pi -p` does. omp runs its extensions in each
    // subagent session too, and its extension reports only the session omp was started for. The
    // OpenCode plugin runs only in the TUI, and reports the session it shows.
    let role = match runtime {
        Runtime::Claude if claude::in_process(input) => Role::Inner,
        Runtime::Codex if text("transcript_path").is_none() => Role::Unmarked,
        Runtime::Pi | Runtime::Omp if text("mode").as_deref() != Some("tui") => Role::Unmarked,
        _ => Role::Own,
    };
    let settings_from = |pairs: &[(&str, &str)]| -> Map<String, Value> {
        pairs
            .iter()
            .filter_map(|(field, key)| Some(((*key).to_owned(), Value::from(text(field)?))))
            .collect()
    };
    Ok(match runtime {
        Runtime::Agy => Report {
            native_id: text("conversationId").context("hook input without conversationId")?,
            role,
            transcript: Some(text("transcriptPath").context("hook input without transcriptPath")?),
            resumable: true,
            settings: Map::new(),
            record_length: None,
        },
        Runtime::Claude | Runtime::Codex => Report {
            native_id: text("session_id").context("hook input without session_id")?,
            role,
            transcript: text("transcript_path"),
            resumable: role == Role::Own,
            // Neither runtime's session start carries the effort; plan time reads it from each record.
            settings: settings_from(&[("model", "model")]),
            record_length: None,
        },
        Runtime::Pi => {
            let file = text("session_file");
            let mut settings = settings_from(&[
                ("provider", "provider"),
                ("model", "model"),
                ("thinking", "effort"),
            ]);
            // Pi replaces its process's title, and with it the arguments the kernel keeps, so the
            // extension passes them. One written before it did leaves the saved flags.
            if let Some(args) = input.get("argv").and_then(Value::as_array) {
                let args: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
                let flags = pi::launch_flags(&args);
                let flags = if flags.is_empty() {
                    Value::Null
                } else {
                    flags.into()
                };
                settings.insert("launch_flags".to_owned(), flags);
            }
            Report {
                native_id: text("session_id")
                    .or_else(|| file.clone())
                    .context("hook input without session_id or session_file")?,
                role,
                resumable: role == Role::Own && file.is_some(),
                transcript: file,
                settings,
                record_length: input.get("session_file_size").and_then(Value::as_u64),
            }
        }
        Runtime::Omp => {
            let file = text("session_file");
            Report {
                native_id: text("session_id").context("hook input without session_id")?,
                role,
                resumable: role == Role::Own && file.is_some(),
                transcript: file,
                // omp takes the model and thinking level from the session file it resumes.
                settings: Map::new(),
                record_length: input.get("record_length").and_then(Value::as_u64),
            }
        }
        // OpenCode takes the agent and model from the session it reopens.
        Runtime::OpenCode => Report {
            native_id: text("session_id").context("hook input without session_id")?,
            role,
            resumable: true,
            transcript: None,
            settings: Map::new(),
            record_length: input.get("record_length").and_then(Value::as_u64),
        },
        Runtime::Acp => bail!("`rexume acp` reports the conversation it runs itself"),
    })
}

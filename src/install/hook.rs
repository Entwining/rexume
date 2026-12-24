use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{Dirs, Outcome, read_json, write_json};

/// Each runtime's hook settings, or why install leaves the runtime alone.
pub(super) type Target = std::result::Result<PathBuf, String>;

pub(super) struct Targets {
    pub(super) claude: Target,
    pub(super) codex: Target,
}

impl Targets {
    pub(super) fn new(dirs: &Dirs) -> Self {
        Self {
            claude: dirs.claude.usable().map(|dir| dir.join("settings.json")),
            codex: dirs.codex.usable().map(|dir| dir.join("hooks.json")),
        }
    }
}

pub(super) const CLAUDE_EVENTS: [&str; 4] =
    ["SessionStart", "UserPromptSubmit", "Stop", "StopFailure"];
pub(super) const CODEX_EVENTS: [&str; 1] = ["SessionStart"];

pub fn refresh_claude_hooks(dirs: &Dirs) -> Result<&'static str> {
    let Ok(path) = Targets::new(dirs).claude else {
        return Ok("skipped");
    };
    let settings = read_json(&path)?;
    let Some(hook) = ours(&settings, "SessionStart", "claude") else {
        return Ok("absent");
    };
    let hook = json!({ "type": "command", "command": hook["command"], "timeout": 5 });
    Ok(add_hook(dirs, &Ok(path), "claude", &CLAUDE_EVENTS[1..], &hook)?.0)
}

pub fn missing_claude_hooks(dirs: &Dirs) -> Result<Vec<&'static str>> {
    let path = Targets::new(dirs).claude.map_err(anyhow::Error::msg)?;
    let settings = read_json(&path)?;
    if ours(&settings, "SessionStart", "claude").is_none() {
        return Ok(Vec::new());
    }
    Ok(CLAUDE_EVENTS[1..]
        .iter()
        .copied()
        .filter(|event| ours(&settings, event, "claude").is_none())
        .collect())
}

fn ours<'a>(settings: &'a Value, event: &str, runtime: &str) -> Option<&'a Value> {
    settings
        .get("hooks")?
        .get(event)?
        .as_array()?
        .iter()
        .filter_map(|group| group.get("hooks").and_then(Value::as_array))
        .flatten()
        .find(|h| is_ours(h, runtime))
}

fn is_ours(hook: &Value, runtime: &str) -> bool {
    let Some(argv) = hook
        .get("command")
        .and_then(Value::as_str)
        .and_then(shlex::split)
    else {
        return false;
    };
    matches!(argv.as_slice(), [exe, report, r]
        if Path::new(exe).file_name().is_some_and(|n| n == "rexume") && report == "report" && r == runtime)
}

/// Appends the hook in a group of its own: Codex keys a hook's approval by its position.
pub(super) fn add_hook(
    dirs: &Dirs,
    path: &Target,
    runtime: &str,
    events: &[&str],
    hook: &Value,
) -> Result<Outcome> {
    let path = match path {
        Ok(path) => path,
        Err(note) => return Ok(("skipped", Some(note.clone()))),
    };
    let dir = path.parent().unwrap_or(path);
    if !dir.is_dir() {
        return Ok((
            "skipped",
            Some(format!("`{}` does not exist", dirs.show(dir))),
        ));
    }
    let mut settings = read_json(path)?;
    let mut added = false;
    for event in events {
        if ours(&settings, event, runtime).is_none() {
            groups(&mut settings, event)
                .with_context(|| format!("failed to update `{}`", path.display()))?
                .push(json!({ "hooks": [hook] }));
            added = true;
        }
    }
    if !added {
        return Ok(("unchanged", None));
    }
    write_json(path, &settings)?;
    Ok(("created", None))
}

fn groups<'a>(settings: &'a mut Value, event: &str) -> Result<&'a mut Vec<Value>> {
    settings
        .as_object_mut()
        .context("the file is not a JSON object")?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("`hooks` is not an object")?
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .with_context(|| format!("`hooks.{event}` is not an array"))
}

pub(super) fn remove_hook(path: &Target, runtime: &str, events: &[&str]) -> Result<Outcome> {
    let path = match path {
        Ok(path) => path,
        Err(note) => return Ok(("skipped", Some(note.clone()))),
    };
    if !path.exists() {
        return Ok(("absent", None));
    }
    let mut settings = read_json(path)?;
    let mut removed = false;
    for event in events {
        let Some(groups) = settings
            .pointer_mut(&format!("/hooks/{event}"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        let mut here = false;
        for group in groups.iter_mut() {
            if let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                let count = hooks.len();
                hooks.retain(|h| !is_ours(h, runtime));
                here |= hooks.len() != count;
            }
        }
        if here {
            groups.retain(|group| {
                group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|hooks| !hooks.is_empty())
            });
        }
        removed |= here;
    }
    if !removed {
        return Ok(("absent", None));
    }
    write_json(path, &settings)?;
    Ok(("removed", None))
}

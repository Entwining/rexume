use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Agent, write};
use crate::store::create_private_dir;

/// Which agents Rexume has set up once, and which the user removed with `uninstall --agent`. The
/// files alone cannot tell an agent that was never set up, which the daemon sets up when it
/// starts, from one whose extension the user deleted, which it leaves deleted.
///
/// Names stay as text, so that a record a newer version wrote keeps the agents this one does not
/// know.
#[derive(Default)]
pub struct Record {
    seen: BTreeSet<String>,
    disabled: BTreeSet<String>,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("integrations.json")
}

fn names(value: &Value, key: &str, path: &Path) -> Result<BTreeSet<String>> {
    value
        .get(key)
        .and_then(Value::as_array)
        .and_then(|names| {
            names
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect()
        })
        .with_context(|| format!("`{}` has no list of names in `{key}`", path.display()))
}

impl Record {
    /// `None` when there is no record, as before the first install of a version that keeps one.
    pub fn load(state_dir: &Path) -> Result<Option<Self>> {
        let path = path(state_dir);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(e).with_context(|| format!("failed to read `{}`", path.display()));
            }
        };
        let value: Value = serde_json::from_str(&text)
            .with_context(|| format!("failed to parse `{}`", path.display()))?;
        if value.get("version") != Some(&json!(1)) {
            bail!("`{}` is not a version this rexume reads", path.display());
        }
        Ok(Some(Self {
            seen: names(&value, "seen", &path)?,
            disabled: names(&value, "disabled", &path)?,
        }))
    }

    /// The record of an installation from before Rexume kept one.
    pub(super) fn before_record() -> Self {
        let mut record = Self::default();
        for agent in Agent::BEFORE_RECORD {
            record.see(agent);
        }
        record
    }

    pub(super) fn save(&self, state_dir: &Path) -> Result<()> {
        create_private_dir(state_dir)?;
        let mut text = serde_json::to_string_pretty(
            &json!({ "version": 1, "seen": self.seen, "disabled": self.disabled }),
        )?;
        text.push('\n');
        write(&path(state_dir), text.as_bytes())?;
        Ok(())
    }

    pub(super) fn remove(state_dir: &Path) -> Result<()> {
        let path = path(state_dir);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                Err(e).with_context(|| format!("failed to remove `{}`", path.display()))
            }
            _ => Ok(()),
        }
    }

    pub fn is_disabled(&self, agent: Agent) -> bool {
        self.disabled.contains(agent.name())
    }

    pub(super) fn is_seen(&self, agent: Agent) -> bool {
        self.seen.contains(agent.name())
    }

    pub(super) fn see(&mut self, agent: Agent) {
        self.seen.insert(agent.name().to_owned());
    }

    pub(super) fn disable(&mut self, agent: Agent) {
        self.see(agent);
        self.disabled.insert(agent.name().to_owned());
    }

    pub(super) fn enable(&mut self, agent: Agent) {
        self.disabled.remove(agent.name());
    }

    /// The disabled agents' names, in order.
    pub fn disabled(&self) -> Vec<String> {
        self.disabled.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_keeps_what_it_is_told_and_names_it_does_not_know() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path().join("state");
        assert!(Record::load(&state)?.is_none());

        let mut record = Record::default();
        record.see(Agent::Claude);
        record.disable(Agent::Pi);
        record.save(&state)?;
        let record = Record::load(&state)?.unwrap();
        assert!(record.is_seen(Agent::Claude) && !record.is_disabled(Agent::Claude));
        assert!(
            record.is_seen(Agent::Pi) && record.is_disabled(Agent::Pi),
            "a disabled agent is not set up as a new one once it is enabled"
        );
        assert!(!record.is_seen(Agent::Agy));

        std::fs::write(
            path(&state),
            r#"{"version":1,"seen":["later"],"disabled":["later","pi"]}"#,
        )?;
        let mut record = Record::load(&state)?.unwrap();
        record.enable(Agent::Pi);
        record.save(&state)?;
        assert_eq!(Record::load(&state)?.unwrap().disabled(), ["later"]);

        std::fs::write(path(&state), r#"{"version":2,"seen":[],"disabled":[]}"#)?;
        assert!(Record::load(&state).is_err());
        Record::remove(&state)?;
        Record::remove(&state)?;
        assert!(Record::load(&state)?.is_none());
        Ok(())
    }

    #[test]
    fn an_interactive_worker_is_refused_when_the_record_shows_its_agent_without_rexume()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path().join("state");
        let followed = |words: &[&str]| {
            let command: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
            super::super::check_followed(&state, &command).map_err(|e| e.to_string())
        };
        assert_eq!(followed(&["agy", "-i", "task"]), Ok(()), "no record");

        let mut record = Record::default();
        record.see(Agent::Claude);
        record.disable(Agent::Pi);
        record.save(&state)?;
        assert_eq!(followed(&["/opt/bin/claude", "task"]), Ok(()));
        assert_eq!(
            followed(&["rexume", "acp", "task", "--", "agy", "acp"]),
            Ok(())
        );
        assert_eq!(followed(&["some-agent", "pi"]), Ok(()));
        let disabled = followed(&["env", "PI_CACHE_RETENTION=long", "pi", "task"]).unwrap_err();
        assert!(
            disabled.contains("`rexume install --agent pi`"),
            "{disabled}"
        );
        let new = followed(&["agy", "-i", "task"]).unwrap_err();
        assert!(new.contains("has not set agy up"), "{new}");
        Ok(())
    }
}

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{Runtime, Sent};

impl Runtime {
    /// Where the inboxes and the control directories are, one directory in each per conversation.
    pub fn conversation_dirs(self, state_dir: &Path) -> impl Iterator<Item = PathBuf> {
        [
            self.inbox(state_dir, ""),
            Some(self.control_dir(state_dir, "")),
        ]
        .into_iter()
        .flatten()
    }
}

pub fn dir(root: &Path, native_id: &str) -> PathBuf {
    root.join(native_id.replace('/', "_"))
}

pub fn send(inbox: &Path, id: &str, text: &str, steer: bool) -> Result<Sent> {
    crate::store::create_private_dir(inbox)?;
    let mut file = tempfile::NamedTempFile::with_prefix_in(".", inbox)?;
    let mut message = json!({ "text": text });
    if steer {
        message["steer"] = true.into();
    }
    file.write_all(message.to_string().as_bytes())?;
    file.persist(inbox.join(format!("{id}.json")))?;
    Ok(Sent::Handed)
}

pub fn accepted(inbox: &Path, id: &str) -> bool {
    inbox.join(format!("{id}.accepted")).exists()
}

/// Takes the oldest message out, by its ID, a UUIDv7. Renaming the file first keeps a message from
/// reaching the agent twice.
pub fn take(inbox: &Path) -> Result<Option<String>> {
    let mut oldest: Option<PathBuf> = None;
    for entry in
        std::fs::read_dir(inbox).with_context(|| format!("failed to read `{}`", inbox.display()))?
    {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "json")
            && oldest.as_ref().is_none_or(|oldest| path < *oldest)
        {
            oldest = Some(path);
        }
    }
    let Some(pending) = oldest else {
        return Ok(None);
    };
    let accepted = pending.with_extension("accepted");
    let read = || -> Result<String> {
        std::fs::rename(&pending, &accepted)?;
        let message: Value = serde_json::from_slice(&std::fs::read(&accepted)?)?;
        let text = message.get("text").and_then(Value::as_str);
        Ok(text.context("it has no text")?.to_owned())
    };
    read()
        .map(Some)
        .with_context(|| format!("failed to take the message `{}`", pending.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_taken_once_each_from_the_oldest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for id in ["2", "3", "1"] {
            send(dir.path(), id, &format!("message {id}"), false)?;
        }
        std::fs::write(dir.path().join(".partial"), "")?;
        for id in ["1", "2", "3"] {
            assert_eq!(take(dir.path())?, Some(format!("message {id}")));
            assert!(accepted(dir.path(), id));
        }
        assert_eq!(take(dir.path())?, None);
        // One that cannot be read is out of the way of the next.
        std::fs::write(dir.path().join("4.json"), "{}")?;
        assert!(take(dir.path()).is_err());
        assert_eq!(take(dir.path())?, None);
        Ok(())
    }
}

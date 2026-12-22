use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

pub fn validate(native_id: &str) -> Result<()> {
    if native_id.is_empty() || native_id.starts_with('.') || native_id.contains('/') {
        bail!("`{native_id}` cannot name a record");
    }
    Ok(())
}

/// The line goes in one write to a file opened for appending, so that a reader sees it whole or
/// not yet.
pub fn append(path: &Path, native_id: &str, event: &Value) -> Result<()> {
    validate(native_id)?;
    crate::store::create_private_dir(path.parent().context("record has no directory")?)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(&line))
        .with_context(|| format!("failed to append to `{}`", path.display()))
}

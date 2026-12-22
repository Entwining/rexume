use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

/// The turns of one conversation, as the daemon reads them (`runtime::acp::Parser`). Each line goes
/// in one write to a file opened for appending, so that a reader sees it whole or not yet.
pub struct Record {
    path: PathBuf,
    file: File,
}

impl Record {
    pub fn create(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("failed to open `{}`", path.display()))?;
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    pub fn append(&mut self, line: &Value) -> Result<()> {
        self.file
            .write_all(format!("{line}\n").as_bytes())
            .with_context(|| format!("failed to write `{}`", self.path.display()))
    }

    pub fn length(&self) -> Result<u64> {
        Ok(self.file.metadata()?.len())
    }
}

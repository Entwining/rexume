use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::WAIT;
use crate::runtime::Lines;

/// The turns of one conversation, as the daemon reads them (`runtime::acp::Parser`). Each line goes
/// in one write to a file opened for appending, so that a reader sees it whole or not yet. The file
/// is locked while the host runs, so that no other host opens the conversation.
pub struct Record {
    pub path: PathBuf,
    file: File,
}

/// What the hosts before this one left in the record.
#[derive(Default)]
pub struct Past {
    pub turns: u64,
    /// The last turn, when nothing ended it.
    pub cut: Option<u64>,
    /// The last agent's process, and a time shortly after its start.
    pub agent: Option<(i64, i64)>,
}

impl Record {
    /// Waits for a host that still has the conversation: one whose terminal ended with the Rex
    /// server is about to exit.
    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("failed to open `{}`", path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => wait_for_lock(&file)?,
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    pub fn past(&self) -> Result<Past> {
        let mut past = Past::default();
        for line in Lines::new(&self.path, 0).read()? {
            let line = line?;
            let turn = line["turn"].as_u64();
            match line["type"].as_str() {
                Some("session") => past.agent = line["pid"].as_i64().zip(line["started"].as_i64()),
                Some("prompt") => {
                    past.turns = turn.unwrap_or(past.turns);
                    past.cut = turn;
                }
                Some("end") if turn == past.cut => past.cut = None,
                _ => {}
            }
        }
        Ok(past)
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

fn wait_for_lock(file: &File) -> Result<()> {
    println!("Waiting for the conversation's last process to stop.");
    let waiting = file.try_clone()?;
    let (locked, result) = mpsc::channel();
    // The wait has no deadline of its own. The thread ends with the process.
    std::thread::spawn(move || locked.send(waiting.lock()));
    match result.recv_timeout(WAIT) {
        Ok(result) => Ok(result?),
        Err(_) => bail!("the conversation is still open in another `rexume acp`; use that one"),
    }
}

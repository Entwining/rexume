//! The owner's side of an integration's test, through the same `Operation` the task commands use.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use super::super::{Control, Operation};
use crate::runtime::Runtime;
use crate::runtime::tests::node;

const OWNER: &str = include_str!("owner.mjs");

pub(crate) struct Owner<'a> {
    pub runtime: Runtime,
    pub home: &'a Path,
    pub native_id: &'a str,
}

impl Owner<'_> {
    pub fn state(&self) -> PathBuf {
        self.home.join(".local/state/rexume")
    }

    fn operation(&self, state: &Path, control: &Control) -> Result<Operation> {
        Operation::new(self.runtime, state, self.native_id, control).context("no operation")
    }

    /// An intent already there when the integration starts.
    pub fn intend(&self, control: &Control) -> Result<()> {
        self.operation(&self.state(), control)?.intend(None)
    }

    /// An intent the harness publishes when it gets to it.
    pub fn stage(&self, control: &Control) -> Result<()> {
        self.operation(&self.home.join("staged"), control)?
            .intend(None)
    }

    pub fn sees(&self, control: &Control) -> Result<Value> {
        let look = self.operation(&self.state(), control)?.look()?;
        Ok(look.map_or(json!(null), |look| json!(look.state)))
    }

    /// The controls the integration's report said it handles.
    pub fn reported(&self) -> Result<Value> {
        let report = std::fs::read(self.home.join("report.json"))?;
        Ok(serde_json::from_slice::<Value>(&report)?["controls"].take())
    }

    /// Runs `harness` with the integration, the owner's module, the home, and the staged and the
    /// real control directory, and returns what it printed.
    pub fn run(&self, source: &str, harness: &str) -> Result<Value> {
        let integration = self.home.join("integration.ts");
        std::fs::write(&integration, source)?;
        let module = self.home.join("owner.mjs");
        std::fs::write(&module, OWNER)?;
        let rexume = self.home.join("rexume");
        let report = self.home.join("report.json");
        let script = format!("#!/bin/sh\n/bin/cat > '{}'\n", report.display());
        std::fs::write(&rexume, script)?;
        std::fs::set_permissions(&rexume, PermissionsExt::from_mode(0o755))?;
        let dir = |state: &Path| self.runtime.control_dir(state, self.native_id);
        let out = Command::new(node()?)
            .args(["--input-type=module", "-e", harness])
            .args([&integration, &module, &self.home.to_path_buf()])
            .args([dir(&self.home.join("staged")), dir(&self.state())])
            .env_clear()
            .env("PATH", self.home)
            .env("HOME", self.home)
            .env("REX_BLOCK", "block:b")
            .output()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::ensure!(out.status.success(), "the harness failed: {stderr}");
        Ok(serde_json::from_slice(&out.stdout)?)
    }
}

pub(crate) fn record_lines(path: &Path) -> Result<Vec<Value>> {
    std::fs::read_to_string(path)?
        .lines()
        .map(|line| Ok(serde_json::from_str(line)?))
        .collect()
}

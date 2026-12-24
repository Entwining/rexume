use std::ffi::OsString;
use std::path::PathBuf;

use crate::task;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value};

pub(super) const META_LIMIT: usize = 1024;

pub(super) fn meta(value: Option<OsString>) -> Result<String> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok("{}".to_owned());
    };
    let text = value
        .into_string()
        .map_err(|_| anyhow!("REXUME_TASK_META is not UTF-8 text"))?;
    if text.len() > META_LIMIT {
        bail!("REXUME_TASK_META is larger than 1 KiB");
    }
    serde_json::from_str::<Map<String, Value>>(&text)
        .context("REXUME_TASK_META is not a JSON object")?;
    Ok(text)
}

pub(super) fn absolute_path(text: &str) -> Result<PathBuf, &'static str> {
    let path = PathBuf::from(text);
    path.is_absolute()
        .then_some(path)
        .ok_or("not an absolute path")
}

pub(super) fn destination(
    cwd: Option<PathBuf>,
    host: Option<String>,
    session: Option<String>,
    revision: Option<String>,
) -> Result<(PathBuf, Option<task::Remote>)> {
    let remote = match (host, session, revision) {
        (Some(host), Some(session), Some(revision)) => Some(task::Remote {
            host,
            session,
            revision,
        }),
        (None, None, None) => None,
        _ => bail!("incomplete remote route"),
    };
    let cwd = if remote.is_some() {
        cwd.context("remote work requires --cwd")?
    } else {
        std::fs::canonicalize(cwd.unwrap_or_else(|| PathBuf::from(".")))
            .context("cannot resolve worker directory")?
    };
    Ok((cwd, remote))
}

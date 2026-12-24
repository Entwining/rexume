use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use unicode_width::UnicodeWidthChar;

use super::{FOREGROUND, Foreground, Restorer};
use crate::rex::{CallError, Rex, items, str_at};
use crate::store::{Store, live_of};

pub(super) const STARTING: &str = "the shell is in canonical mode";

pub(super) fn located(
    rex: &mut Rex,
    store: &Store,
    instance: &str,
    block: &str,
) -> anyhow::Result<Option<(String, String)>> {
    Ok(match live_of(store.conn(), instance, block)? {
        Some(live) => rex.block_session(&live)?.map(|session| (session, live)),
        None => None,
    })
}

impl Restorer {
    // A move or a hold can win the race with the read. Only reconciliation
    // removes the block. Let its next event retry the read, even for the same PID.
    pub(super) fn absent(
        &mut self,
        store: &mut Store,
        instance: &str,
        restore: &super::Open,
        until: i64,
    ) -> anyhow::Result<Option<i64>> {
        self.read.remove(&restore.block);
        if store.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM block WHERE lineage = ?1 AND instance_id = ?2)",
            params![restore.block, instance],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok((crate::store::now_ms() < until).then_some(until));
        }
        super::skip(store, instance, restore, "the pane closed")
    }

    pub(super) fn unchanged(
        &mut self,
        store: &Store,
        block: &str,
        until: i64,
        now: i64,
    ) -> anyhow::Result<bool> {
        let foreground: Foreground = store
            .conn()
            .query_row(FOREGROUND, params![block], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?
            .unwrap_or_default();
        if now < until && self.read.get(block) == Some(&foreground) {
            return Ok(true);
        }
        self.starting.remove(block);
        self.read.insert(block.to_owned(), foreground);
        Ok(false)
    }

    pub(super) fn schedule_probe(&mut self) {
        if self.starting.is_empty() {
            self.probe = None;
        } else {
            self.probe
                .get_or_insert_with(|| Instant::now() + Duration::from_millis(200));
        }
    }

    pub fn probe_deadline(&self) -> Option<Instant> {
        self.probe
    }

    // Only a mode change should wake unrelated pending continuations and task deliveries.
    pub fn startup_changed(&mut self, rex: &mut Rex, now: Instant) -> bool {
        if self.probe.is_none_or(|at| at > now) {
            return false;
        }
        let before = self.starting.len();
        self.starting.retain(|block, (session, live)| {
            let changed = match rex.block_method(session, live, "input_mode") {
                Ok(mode) => mode.get("canonical") == Some(&Value::Bool(false)),
                Err(e) => e.not_found(),
            };
            if changed {
                self.read.remove(block);
            }
            !changed
        });
        self.probe = None;
        self.schedule_probe();
        before != self.starting.len()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pane {
    /// `typed_after`: text other than a right-hand prompt follows the cursor on its row, which a
    /// close would lose; the gate's line clears it except in a vi keymap.
    Shell {
        typed_after: bool,
    },
    Starting,
    Busy(String),
    Gone,
}

pub fn read(rex: &mut Rex, session: &str, block: &str) -> Result<Pane, CallError> {
    let mut call =
        |method: &str, args: Value| match rex.block_method_with(session, block, method, &args) {
            Err(e) if e.not_found() => Ok(None),
            result => result.map(Some),
        };
    // Rex can start a resumed program after this same shell reads its startup files.
    // A line queued in canonical mode would then go to the program.
    let Some(input) = call("input_mode", json!({}))? else {
        return Ok(Pane::Gone);
    };
    let Some(process) = call("process", json!({}))? else {
        return Ok(Pane::Gone);
    };
    if let Some(busy) = foreground(&process, |pid| {
        crate::proc::launch(pid).map(|l| l.argv.len())
    }) {
        return Ok(Pane::Busy(busy));
    }
    if input.get("canonical") != Some(&Value::Bool(false)) {
        return Ok(Pane::Starting);
    }
    let (Some(text), Some(vt)) = (
        call("format", json!({}))?,
        call("format", json!({ "format": "vt", "extra_cursor": true }))?,
    ) else {
        return Ok(Pane::Gone);
    };
    let text = str_at(&text, "/content").unwrap_or("");
    Ok(
        match at_prompt(text, str_at(&vt, "/content").unwrap_or("")) {
            None => Pane::Busy("the cursor of the pane could not be read".into()),
            Some(None) => Pane::Busy(
                "text is typed in the pane, or its prompt does not end in a space".into(),
            ),
            Some(Some((_, after))) if after.trim().is_empty() => Pane::Shell { typed_after: false },
            Some(Some((row, after))) => {
                let Some(size) = call("size", json!({}))? else {
                    return Ok(Pane::Gone);
                };
                let columns = size
                    .get("columns")
                    .and_then(Value::as_u64)
                    .and_then(|c| usize::try_from(c).ok());
                Pane::Shell {
                    typed_after: typed_after(row, after, columns),
                }
            }
        },
    )
}

/// The login shell Rex starts has at most one ancestor, the terminal's own program (`login` on
/// macOS). A shell with arguments already has a command to run.
fn foreground(process: &Value, argc: impl FnOnce(u32) -> Option<usize>) -> Option<String> {
    if !process.get("last_exit").is_none_or(Value::is_null) {
        return Some("the pane's shell has exited".into());
    }
    let Some(foreground) = process.get("foreground").filter(|f| f.is_object()) else {
        return Some("no program runs in the pane yet".into());
    };
    let name = str_at(foreground, "/argv0")
        .or(str_at(foreground, "/name"))
        .unwrap_or("a program");
    if !name.starts_with('-') || items(process, "/ancestors").len() > 1 {
        return Some(format!("{name} runs in the pane"));
    }
    let pid = foreground
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok());
    match pid.and_then(argc) {
        Some(1) => None,
        Some(_) => Some(format!(
            "{name} runs a command, as when Rex resumes a program"
        )),
        None => Some(format!("the arguments of {name} could not be read")),
    }
}

/// In zsh, Ctrl-E and Ctrl-U clear only the current buffer line, so lines below would run with
/// the gate.
fn at_prompt<'a>(text: &'a str, vt: &str) -> Option<Option<(&'a str, &'a str)>> {
    let (row, column) = cursor(vt)?;
    let mut rows = text.lines().skip(row);
    let line = rows.next().unwrap_or("");
    let mut width = 0;
    let mut before = None;
    let mut at = line.len();
    for (index, c) in line.char_indices() {
        let next = width + c.width().unwrap_or(0);
        if next > column {
            at = index;
            break;
        }
        before = Some(c);
        width = next;
    }
    let blank = width < column || before.is_some_and(char::is_whitespace);
    Some((blank && rows.all(|r| r.trim().is_empty())).then(|| (line, &line[at..])))
}

/// A right-hand prompt is set off from the cursor by a blank and ends in the row's last two
/// columns: zsh leaves the last one blank by default.
fn typed_after(line: &str, after: &str, columns: Option<usize>) -> bool {
    let rest = after.trim_start();
    let width: usize = line
        .trim_end()
        .chars()
        .map(|c| c.width().unwrap_or(0))
        .sum();
    !rest.is_empty()
        && !(rest.len() < after.len() && columns.is_some_and(|columns| width + 1 >= columns))
}

fn cursor(vt: &str) -> Option<(usize, usize)> {
    let report = vt.strip_suffix('H')?;
    let start = report.rfind("\u{1b}[")?;
    let (row, column) = report[start + 2..].split_once(';')?;
    Some((
        row.parse::<usize>().ok()?.checked_sub(1)?,
        column.parse::<usize>().ok()?.checked_sub(1)?,
    ))
}

/// In zsh and bash emacs keymaps, Ctrl-E then Ctrl-U clears the current line and saves it for
/// Ctrl-Y; vi insert mode leaves text after the cursor to run with the gate.
pub fn line(gate: &[String]) -> Result<String, shlex::QuoteError> {
    let command = shlex::try_join(gate.iter().map(String::as_str))?;
    Ok(format!("\u{5}\u{15} {command}\r"))
}

#[cfg(test)]
mod tests;

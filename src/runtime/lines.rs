mod last;
mod reverse;
pub use last::{last_opened, last_turn};
pub use reverse::last_record;

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use super::input_request::{InputRequest, InputRequests, Resolution};
use super::{Parser, Runtime, Turn, mentions, token};

pub struct Lines {
    path: PathBuf,
    start: u64,
    offset: u64,
    identity: Option<(u64, u64)>,
    skipped: bool,
}

impl Lines {
    pub fn new(path: &Path, start: u64) -> Self {
        Self {
            path: path.to_path_buf(),
            start,
            offset: start,
            identity: None,
            skipped: false,
        }
    }

    pub fn at_end(path: &Path) -> Result<Self> {
        let meta = path.metadata()?;
        Ok(Self {
            identity: Some((meta.dev(), meta.ino())),
            ..Self::new(path, meta.len())
        })
    }

    pub fn read(&mut self) -> Result<Batch<'_>> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Batch {
                    lines: self,
                    reader: None,
                    restarted: false,
                    line: Vec::new(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        let identity = Some((meta.dev(), meta.ino()));
        let restarted =
            (self.identity.is_some() && self.identity != identity) || meta.len() < self.offset;
        if restarted {
            self.offset = self.start.min(meta.len());
            self.skipped = false;
        }
        self.identity = identity;
        file.seek(SeekFrom::Start(self.offset))?;
        Ok(Batch {
            lines: self,
            reader: Some(BufReader::new(file)),
            restarted,
            line: Vec::new(),
        })
    }
}

pub struct Batch<'a> {
    lines: &'a mut Lines,
    reader: Option<BufReader<File>>,
    pub restarted: bool,
    line: Vec<u8>,
}

impl Batch<'_> {
    pub fn next_spanned(&mut self) -> Option<Result<(Value, Span)>> {
        let reader = self.reader.as_mut()?;
        loop {
            self.line.clear();
            let read = match reader.read_until(b'\n', &mut self.line) {
                Ok(read) => read,
                Err(e) => return Some(Err(e.into())),
            };
            let body = self.line.strip_suffix(b"\n")?;
            let start = self.lines.offset;
            self.lines.offset += read as u64;
            match serde_json::from_slice::<Value>(body) {
                Ok(record) => {
                    return Some(Ok((
                        record,
                        Span {
                            start,
                            end: self.lines.offset,
                        },
                    )));
                }
                Err(_) if body.trim_ascii().is_empty() => {}
                Err(_) => {
                    log::warn!(
                        "{}:{start}: not a JSON record, skipped",
                        self.lines.path.display()
                    );
                    self.lines.skipped = true;
                }
            }
        }
    }
}

impl Iterator for Batch<'_> {
    type Item = Result<Value>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_spanned()
            .map(|record| record.map(|(value, _)| value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed {
    pub turn: Turn,
    pub span: Span,
    pub took: Vec<String>,
    /// False when the record's writer ended the turn without word from the agent, which may never
    /// have read what the turn took.
    pub answered: bool,
}

impl Sealed {
    /// A cancelled turn may be a prompt another hook rejected, which took nothing in.
    pub fn received(&self, token: &str) -> bool {
        self.answered && self.turn != Turn::Cancelled && self.took.iter().any(|t| t == token)
    }
}

#[derive(Default)]
pub struct Taken {
    pub starts: HashSet<u64>,
    pub answers: HashSet<String>,
}

impl Taken {
    fn contains(&self, turn: &Sealed) -> bool {
        self.starts.contains(&turn.span.start)
            || matches!(&turn.turn, Turn::Completed { reference, .. }
                if !reference.is_empty() && self.answers.contains(reference))
    }
}

pub struct Tracker {
    runtime: Runtime,
    lines: Lines,
    parser: Parser,
    taken: Taken,
    request: Option<String>,
    /// The request is `delivered` already; one this record shows no receipt of was received in the
    /// record that version 8 replaced.
    delivered: bool,
    receipt: Option<u64>,
    untaken: Option<Sealed>,
    sealed: Vec<(Span, bool)>,
    chosen: Option<Sealed>,
    replaced: bool,
    asked: InputRequests,
}

impl Tracker {
    pub fn new(
        runtime: Runtime,
        path: &Path,
        position: u64,
        taken: Taken,
        request: Option<&(String, bool)>,
    ) -> Self {
        Self {
            runtime,
            lines: Lines::new(path, position),
            parser: runtime.parser(),
            taken,
            request: request.map(|(id, _)| token(id)),
            delivered: request.is_some_and(|&(_, delivered)| delivered),
            receipt: None,
            untaken: None,
            sealed: Vec::new(),
            chosen: None,
            replaced: false,
            asked: InputRequests::default(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.lines.path
    }

    pub fn update(&mut self) -> Result<()> {
        self.update_with_idle(None)
    }

    pub fn update_with_idle(&mut self, idle: Option<super::agy::Idle>) -> Result<()> {
        if self.replaced {
            return Ok(());
        }
        let mut batch = self.lines.read()?;
        if batch.restarted {
            // The position and the taken turns' starts are offsets into the record before it was
            // replaced or cut.
            self.replaced = true;
            return Ok(());
        }
        let mut sealed = Vec::new();
        let mut idle = idle;
        loop {
            if let Some(record) = batch.next_spanned() {
                let (record, span) = record?;
                if let Some(token) = &self.request
                    && self.receipt.is_none()
                    && self.runtime.received(&record) == Some(true)
                    && mentions(&record, token)
                {
                    self.receipt = Some(span.start);
                }
                let between_turns = self.asked.stopped_turn() && !is_open(&self.parser);
                self.parser.feed(&record, span, &mut sealed);
                // A request written after its turn's end belongs to no later turn.
                let started = between_turns && is_open(&self.parser);
                self.asked.feed(&record, started || !sealed.is_empty());
            } else if let (Some(idle), Parser::Agy(parser)) = (idle.take(), &mut self.parser) {
                parser.check_cancel(Some(idle), &mut sealed)?;
            } else {
                break;
            }
            for turn in sealed.drain(..) {
                let took = self.request.as_ref().is_some_and(|t| turn.took.contains(t));
                if let Some(token) = &self.request
                    && self.receipt.is_none()
                    && turn.received(token)
                {
                    self.receipt = Some(turn.span.start);
                }
                let taken = self.taken.contains(&turn);
                self.sealed.push((turn.span, taken));
                if self.chosen.is_some() || taken {
                    continue;
                }
                if took
                    || self.request.is_none()
                    || self.receipt.is_some_and(|at| at < turn.span.end)
                {
                    self.chosen = Some(turn);
                } else if self.delivered && self.untaken.is_none() {
                    self.untaken = Some(turn);
                }
            }
        }
        if self.delivered && self.receipt.is_none() {
            self.receipt = Some(self.lines.start);
            if self.chosen.is_none() {
                self.chosen = self.untaken.take();
            }
        }
        Ok(())
    }

    pub fn chosen(&self) -> Option<&Sealed> {
        self.chosen.as_ref()
    }

    pub fn received(&self) -> bool {
        self.receipt.is_some()
    }

    pub fn turn(&self) -> Turn {
        self.parser.turn()
    }

    /// The open turn's reference, when the record names it.
    pub fn open_turn(&self) -> Option<String> {
        match self.turn() {
            Turn::Open { reference } => reference,
            _ => None,
        }
    }

    pub fn replaced(&self) -> bool {
        self.replaced
    }

    /// The request the worker waits on, by the record.
    pub fn pending_request(&self) -> Option<&InputRequest> {
        self.asked.pending.as_ref()
    }

    /// Whether the latest turn stopped at a request, answerable still or left by a process that is
    /// gone.
    pub fn stopped_at_request(&self) -> bool {
        self.asked.stopped_turn()
    }

    /// How requests ended, for the caller to save before it moves the task's position or ends the
    /// episode that showed one: neither this record nor another tracker of it gives them again
    /// after that.
    pub fn resolutions(&self) -> &[Resolution] {
        &self.asked.resolutions
    }

    /// The transaction that wrote `resolutions` committed.
    pub fn resolutions_saved(&mut self) {
        self.asked.resolutions.clear();
    }

    pub fn unread(&self) -> usize {
        self.sealed.iter().filter(|(_, taken)| !taken).count()
    }

    /// Where the last finished turn no round has taken ends.
    pub fn unread_end(&self) -> Option<u64> {
        let (span, _) = self.sealed.iter().rfind(|(_, taken)| !taken)?;
        Some(span.end)
    }

    pub fn position_after(&self, span: Span) -> u64 {
        let mut position = self.lines.start;
        for (turn, taken) in &self.sealed {
            if turn.start != span.start && !taken {
                break;
            }
            position = turn.end;
        }
        position
    }
}

fn is_open(parser: &Parser) -> bool {
    matches!(parser.turn(), Turn::Open { .. })
}

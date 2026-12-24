use std::path::Path;

use anyhow::Result;

use super::super::{Runtime, Turn};
use super::{Lines, Taken, Tracker};

impl Tracker {
    /// A completed parent turn can still leave a subagent waiting for permission.
    pub fn unused_since(runtime: Runtime, record: &Path, cursor: u64) -> Result<bool> {
        let mut tracker = Self::new(runtime, record, cursor, Taken::default(), None);
        tracker.update()?;
        Ok(tracker.lines.identity.is_some()
            && !tracker.lines.skipped
            && !tracker.replaced()
            && !tracker.stopped_at_request()
            && tracker.chosen().is_none()
            && tracker.turn() == Turn::None)
    }
}

/// `None` when a whole line after `cursor` was not JSON: that line may be what ended the turn.
pub fn last_turn(runtime: Runtime, transcript: &Path, cursor: u64) -> Result<Option<Turn>> {
    Ok(last_opened(runtime, transcript, cursor)?.map(|(turn, _)| turn))
}

/// `last_turn` with the reference the turn had while it was open, which its end does not give.
pub fn last_opened(
    runtime: Runtime,
    transcript: &Path,
    cursor: u64,
) -> Result<Option<(Turn, Option<String>)>> {
    let mut lines = Lines::new(transcript, cursor);
    let mut parser = runtime.parser();
    let mut batch = lines.read()?;
    let mut sealed = Vec::new();
    let mut opened = None;
    while let Some(record) = batch.next_spanned() {
        let (record, span) = record?;
        parser.feed(&record, span, &mut sealed);
        sealed.clear();
        if let Turn::Open { reference } = parser.turn() {
            opened = reference;
        }
    }
    if let super::Parser::Agy(parser) = &mut parser {
        parser.check_cancel(None, &mut sealed)?;
    }
    Ok((!lines.skipped).then(|| (parser.turn(), opened)))
}

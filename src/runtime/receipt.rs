use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;

use super::{Lines, Parser, Runtime, mentions, token};

pub struct Receipt {
    runtime: Runtime,
    lines: Lines,
    parser: Parser,
}

impl Receipt {
    pub fn new(runtime: Runtime, transcript: &Path) -> Self {
        Self {
            runtime,
            lines: Lines::new(transcript, 0),
            parser: runtime.parser(),
        }
    }

    /// A notice's token appears only once it was sent, so a record read at an earlier check cannot
    /// hold it; a turn that took it in before a check may end after it, so the parser keeps its
    /// state.
    pub fn found<'a>(
        &mut self,
        pending: impl IntoIterator<Item = &'a String>,
    ) -> Result<HashSet<String>> {
        let tokens: Vec<(String, &String)> =
            pending.into_iter().map(|id| (token(id), id)).collect();
        let mut found = HashSet::new();
        let mut sealed = Vec::new();
        let mut batch = self.lines.read()?;
        if batch.restarted {
            self.parser = self.runtime.parser();
        }
        while let Some(record) = batch.next_spanned() {
            let (record, span) = record?;
            let received = self.runtime.received(&record);
            if received.is_none() {
                self.parser.feed(&record, span, &mut sealed);
            }
            for (needle, id) in &tokens {
                if (received == Some(true) && mentions(&record, needle))
                    || sealed.iter().any(|turn| turn.received(needle))
                {
                    found.insert((*id).clone());
                }
            }
            sealed.clear();
        }
        Ok(found)
    }
}

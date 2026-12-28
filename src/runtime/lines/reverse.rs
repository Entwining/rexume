use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

use anyhow::Result;
use memchr::{memmem, memrchr_iter};
use serde_json::Value;

/// The last whole line holding `needle` that `pick` takes. The file is read from its end, so a long
/// record costs what follows that line.
pub fn last_record<T>(
    path: &Path,
    needle: &str,
    pick: impl Fn(&Value) -> Option<T>,
) -> Result<Option<T>> {
    const BLOCK: usize = 64 * 1024;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let needle = memmem::Finder::new(needle);
    let mut pos = file.metadata()?.len();
    // What was read of the line the earlier bytes begin. `None` until a newline was read: what
    // follows the last one is a line its writer has not finished.
    let mut rest: Option<Vec<u8>> = None;
    while pos > 0 {
        let carried = rest.as_ref().map_or(0, Vec::len);
        // Reading at least as much again as the line so far copies a long line a bounded number
        // of times.
        let size = usize::try_from(pos).map_or(BLOCK, |left| left.min(BLOCK.max(carried)));
        pos -= size as u64;
        let mut chunk = vec![0; size + carried];
        file.read_exact_at(&mut chunk[..size], pos)?;
        if let Some(rest) = &rest {
            chunk[size..].copy_from_slice(rest);
        }
        let mut end = chunk.len();
        let mut whole = rest.is_some();
        let starts = memrchr_iter(b'\n', &chunk[..size]).map(|newline| newline + 1);
        for start in starts.chain((pos == 0).then_some(0)) {
            let line = &chunk[start..end];
            if whole
                && needle.find(line).is_some()
                && let Some(found) = serde_json::from_slice(line).ok().and_then(|r| pick(&r))
            {
                return Ok(Some(found));
            }
            whole = true;
            end = start.saturating_sub(1);
        }
        if whole {
            chunk.truncate(end);
            rest = Some(chunk);
        }
    }
    Ok(None)
}

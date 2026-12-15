use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::Result;
use serde_json::Value;

pub fn last_record<T>(
    path: &Path,
    needle: &str,
    pick: impl Fn(&Value) -> Option<T>,
) -> Result<Option<T>> {
    const BLOCK: u64 = 64 * 1024;
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let needle = needle.as_bytes();
    let mut pos = file.metadata()?.len();
    let mut carry = Vec::new();
    let mut unfinished = true;
    while pos > 0 {
        let start = pos.saturating_sub(BLOCK);
        let mut chunk = vec![0; usize::try_from(pos - start)?];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk)?;
        chunk.append(&mut carry);
        let mut lines: Vec<&[u8]> = chunk.split(|b| *b == b'\n').collect();
        if unfinished {
            unfinished = lines.len() == 1;
            lines.pop();
        }
        if start > 0 && !lines.is_empty() {
            carry = lines.remove(0).to_vec();
        }
        for line in lines.iter().rev() {
            if !line.windows(needle.len()).any(|w| w == needle) {
                continue;
            }
            if let Some(found) = serde_json::from_slice(line).ok().and_then(|r| pick(&r)) {
                return Ok(Some(found));
            }
        }
        pos = start;
    }
    Ok(None)
}

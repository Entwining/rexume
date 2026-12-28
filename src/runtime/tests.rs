use std::collections::HashSet;
use std::io::Write;
use std::path::Path;

use anyhow::Context;
use serde_json::json;

use super::lines::last_record;
use super::*;

pub(super) fn settings(pairs: &[(&str, &str)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), Value::from(*value)))
        .collect()
}

pub(super) fn transcript(lines: &[&str]) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
    file
}

pub(crate) fn receipt_line(runtime: Runtime, token: &str) -> Value {
    match runtime {
        Runtime::Pi => json!({"type": "custom_message", "id": "n1", "customType": "rexume",
                              "content": format!("{token} go"), "display": true}),
        Runtime::Omp => json!({"event": "received", "token": token}),
        Runtime::OpenCode => json!({"id": "msg_n1", "type": "user", "received": token}),
        Runtime::Acp => json!({"type": "prompt", "turn": 7, "tokens": [token]}),
        _ => unimplemented!("{runtime} takes no notice through an inbox"),
    }
}

pub(crate) fn answer_lines(runtime: Runtime, id: &str, text: &str) -> Vec<Value> {
    match runtime {
        Runtime::Pi => vec![
            json!({"type": "message", "id": id, "message": {"role": "assistant",
                              "stopReason": "stop", "content": [{"type": "text", "text": text}]}}),
        ],
        Runtime::Omp => {
            vec![json!({"event": "end", "id": id, "stop_reason": "stop", "answer": text})]
        }
        Runtime::OpenCode => vec![
            json!({"id": id, "type": "assistant", "finish": "stop", "text": text}),
            json!({"id": format!("{id}-idle"), "type": "idle", "outcome": "succeeded"}),
        ],
        Runtime::Acp => {
            vec![json!({"type": "end", "turn": 7, "stop_reason": "end_turn", "answer": text})]
        }
        _ => unimplemented!("{runtime} takes no notice through an inbox"),
    }
}

pub(crate) fn append_to_record(
    runtime: Runtime,
    state_dir: &Path,
    native_id: &str,
    transcript: &Path,
    lines: &[Value],
) -> Result<()> {
    let path = match runtime {
        Runtime::Pi => transcript.to_owned(),
        Runtime::Omp => omp::record(state_dir, native_id),
        Runtime::OpenCode => opencode::record(state_dir, native_id),
        Runtime::Acp => acp::record(state_dir, native_id),
        _ => unimplemented!("{runtime} takes no notice through an inbox"),
    };
    std::fs::create_dir_all(path.parent().context("no directory")?)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    for line in lines {
        writeln!(file, "{line}")?;
    }
    Ok(())
}

/// A version manager's `node` may be a shim that needs the `PATH` a harness replaces.
pub(super) fn node() -> Result<String> {
    let node = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .context("this test runs TypeScript in Node")?;
    Ok(String::from_utf8(node.stdout)?.trim().to_owned())
}

const PROMPT: &str = r#"{"event":"prompt","prompt_id":"p1","token":null}"#;
const ANSWER: &str = r#"{"event":"stop","prompt_id":"p1","id":"s1","answer":"Done."}"#;

fn tracker(path: &Path) -> Tracker {
    Tracker::new(Runtime::Claude, path, 0, Taken::default(), None)
}

fn chosen_text(tracker: &Tracker) -> Option<String> {
    match tracker.chosen().map(|sealed| &sealed.turn) {
        Some(Turn::Completed { text, .. }) => Some(text.clone()),
        _ => None,
    }
}

#[test]
fn a_tracker_reads_only_whole_lines_and_continues_from_them() -> Result<()> {
    let mut file = transcript(&[PROMPT]);
    let mut tracker = tracker(file.path());
    tracker.update()?;
    assert!(tracker.chosen().is_none());
    let (head, tail) = ANSWER.split_at(20);
    write!(file, "{head}")?;
    file.flush()?;
    tracker.update()?;
    assert!(tracker.chosen().is_none());
    writeln!(file, "{tail}")?;
    file.flush()?;
    tracker.update()?;
    let answered = std::fs::metadata(file.path())?.len();
    assert_eq!(chosen_text(&tracker).as_deref(), Some("Done."));
    assert_eq!(
        tracker.chosen().map(|sealed| sealed.span),
        Some(Span {
            start: 0,
            end: answered
        })
    );
    Ok(())
}

#[test]
fn a_tracker_stops_when_the_record_is_replaced_or_cut() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, format!("{PROMPT}\n"))?;
    let mut cut = tracker(&path);
    cut.update()?;
    std::fs::write(&path, "")?;
    cut.update()?;
    assert!(cut.replaced());
    std::fs::write(&path, format!("{PROMPT}\n{ANSWER}\n"))?;
    cut.update()?;
    assert!(cut.replaced() && cut.chosen().is_none());
    let mut replaced = tracker(&path);
    replaced.update()?;
    let other = dir.path().join("other.jsonl");
    std::fs::write(&other, format!("{PROMPT}\n{ANSWER}\n"))?;
    std::fs::rename(&other, &path)?;
    replaced.update()?;
    assert!(replaced.replaced());
    Ok(())
}

#[test]
fn a_missing_record_has_no_turn_and_other_read_errors_surface() -> Result<()> {
    let dir = tempfile::tempdir()?;
    assert_eq!(
        last_turn(Runtime::Claude, &dir.path().join("absent.jsonl"), 0)?,
        Some(Turn::None)
    );
    assert!(last_turn(Runtime::Claude, dir.path(), 0).is_err());
    Ok(())
}

#[test]
fn only_input_a_finished_turn_took_counts_as_a_receipt() -> Result<()> {
    let mut file = transcript(&[
        r#"{"event":"stop","prompt_id":"p1","id":"s1","answer":"I saw [rexume d2] earlier"}"#,
        r#"{"event":"prompt","prompt_id":"p2","token":"[rexume d2]"}"#,
        r#"{"event":"prompt","prompt_id":"p3","token":"[rexume d1]"}"#,
    ]);
    let pending = ["d1".to_owned(), "d2".to_owned()];
    let mut receipt = Receipt::new(Runtime::Claude, file.path());
    assert!(receipt.found(&pending)?.is_empty());
    writeln!(
        file,
        r#"{{"event":"stop","prompt_id":"p3","id":"s2","answer":"Read."}}"#
    )?;
    file.flush()?;
    assert_eq!(receipt.found(&pending)?, HashSet::from(["d1".to_owned()]));
    Ok(())
}

#[test]
fn pi_and_omp_take_a_shared_id_from_different_inboxes() {
    let state = Path::new("/state");
    assert_eq!(
        Runtime::Pi.inbox(state, "a/b"),
        Some(state.join("inbox/a_b"))
    );
    assert_eq!(
        Runtime::Omp.inbox(state, "a/b"),
        Some(state.join("omp/inbox/a_b"))
    );
}

#[test]
fn claude_resumes_by_id_with_the_reported_settings() {
    let c = Conversation {
        native_id: "id".into(),
        settings: settings(&[("model", "claude-haiku-5-5"), ("effort", "low")]),
        ..Conversation::default()
    };
    assert_eq!(
        Runtime::Claude.resume_argv(&c),
        [
            "claude",
            "--resume",
            "id",
            "--model",
            "claude-haiku-5-5",
            "--effort",
            "low"
        ]
    );
}

#[test]
fn a_line_that_is_not_json_leaves_the_last_turn_unknown() -> Result<()> {
    let file = transcript(&[PROMPT, "{not json", ANSWER]);
    assert_eq!(last_turn(Runtime::Claude, file.path(), 0)?, None);
    let mut tracker = tracker(file.path());
    tracker.update()?;
    assert_eq!(chosen_text(&tracker).as_deref(), Some("Done."));
    Ok(())
}

#[test]
fn a_long_record_reads_the_same_as_a_short_one() -> Result<()> {
    let filler = r#"{"event":"other","prompt_id":"p0"}"#;
    let mut file = transcript(&[]);
    for _ in 0..50_000 {
        writeln!(file, "{filler}")?;
    }
    writeln!(file, "{PROMPT}\n{ANSWER}")?;
    file.flush()?;
    let mut tracker = tracker(file.path());
    tracker.update()?;
    assert_eq!(chosen_text(&tracker).as_deref(), Some("Done."));
    Ok(())
}

#[test]
fn the_last_record_is_found_across_read_blocks_and_not_in_an_unfinished_line() -> Result<()> {
    let pick = |r: &Value| r.get("mode").and_then(Value::as_str).map(str::to_owned);
    let pad = "x".repeat(100_000);
    let mut file = transcript(&[
        r#"{"mode":"old"}"#,
        &format!(r#"{{"mode":"last","pad":"{pad}"}}"#),
        &format!(r#"{{"other":"{pad}"}}"#),
        r#"{"mode":"broken"#,
    ]);
    write!(file, r#"{{"mode":"unfinished","pad":"{pad}"}}"#)?;
    file.flush()?;
    assert_eq!(
        last_record(file.path(), "\"mode\"", pick)?.as_deref(),
        Some("last")
    );
    let other = format!(r#"{{"other":"{pad}"}}"#);
    let first = transcript(&[r#"{"mode":"first"}"#, &other, &other]);
    assert_eq!(
        last_record(first.path(), "\"mode\"", pick)?.as_deref(),
        Some("first")
    );
    let none = transcript(&[&other]);
    assert_eq!(last_record(none.path(), "\"mode\"", pick)?, None);
    let dir = tempfile::tempdir()?;
    assert_eq!(
        last_record(&dir.path().join("absent"), "\"mode\"", pick)?,
        None
    );
    Ok(())
}

#[test]
fn tui_extensions_claim_before_delivery_and_retry_only_after_refusal() -> Result<()> {
    let node = node()?;
    for (runtime, source) in [(Runtime::Pi, pi::EXTENSION), (Runtime::Omp, omp::EXTENSION)] {
        let home = tempfile::tempdir()?;
        let state = home.path().join(".local/state/rexume");
        let inbox = runtime.inbox(&state, "s").context("no inbox")?;
        inbox::send(&inbox, "d", "[rexume d] go", false)?;
        let extension = home.path().join("rexume.ts");
        std::fs::write(&extension, source)?;
        let out = std::process::Command::new(&node)
            .args(["--input-type=module", "-e", include_str!("delivery.mjs")])
            .arg(extension)
            .arg(inbox)
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env("REX_BLOCK", "block:b")
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "{runtime:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

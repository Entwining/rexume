use serde_json::{Value, json};

use super::{WAIT, agents, report, restart, restores};
use crate::common::{Daemon, REXUME, Server, claude, query, wait_until};

#[test]
#[ignore = "needs a Rex server"]
fn a_request_the_servers_end_left_waiting_is_over_once_its_conversation_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let transcript = dir.path().join("story.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let hook = json!({ "session_id": "story", "source": "resume" });
    let (bin, runs) = claude::stand_in(
        dir.path(),
        &format!(
            "open(my $r, '|-', '{REXUME}', 'report', 'claude', '--state-dir', '{}') or die $!; print $r '{hook}'; close $r; sleep 600;",
            state.display()
        ),
    );
    claude::turn(&state, "story", "p1", "Write a story", None);
    let record = state.join("claude/story.jsonl");
    let mut text = std::fs::read_to_string(&record).unwrap();
    let request = json!({ "event": "permission", "id": "r1", "title": "Run a command" });
    text.push_str(&format!("{request}\n"));
    std::fs::write(&record, text).unwrap();
    let control = state.join("claude/control/story");
    std::fs::create_dir_all(&control).unwrap();
    std::fs::write(
        control.join("answer-r1.intent"),
        r#"{"option":"allow","at":1}"#,
    )
    .unwrap();

    let mut server = Server::start(dir.path(), Some(&bin));
    let daemon = Daemon::start(&server, &state);
    wait_until("the daemon's first epoch", WAIT, || {
        query::<i64>(&state, "SELECT id FROM epoch")
    });
    let (_, blocks, fg) = agents(&server, &state, dir.path());
    report(&state, &transcript, &blocks, &fg);
    restart(&mut server, &state, &bin, 1, true);

    let read = |path| -> Option<Value> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(text.lines().last()?).ok()
    };
    let done = wait_until("the answer to be closed", WAIT, || {
        read(control.join("answer-r1.done"))
    });
    assert_eq!(
        done,
        json!({ "outcome": "closed", "reason": "not_pending" })
    );
    assert_eq!(read(record), Some(json!({ "event": "session" })));
    assert_eq!(restores(&server, &state)[0].2.as_deref(), Some("agent"));
    assert!(!claude::runs(&runs, 1)[0].1.contains("[rexume "));
    drop(daemon);
}

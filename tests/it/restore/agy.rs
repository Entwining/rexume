use serde_json::json;

use super::{WAIT, agents, restart, restores};
use crate::common::{Daemon, REXUME, Server, claude, db, query, readable, wait_until};

#[test]
#[ignore = "needs a Rex server"]
fn only_the_standalone_tui_reports_and_resumes_its_unfinished_turn() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let transcript = dir.path().join("story.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let input = json!({"hookEventName":"PreInvocation","invocationNum":0,
        "conversationId":"story","rootConversationId":"story","transcriptPath":transcript});
    let (bin, runs) = claude::stand_in(
        dir.path(),
        &format!(
            r#"open(my $r, '|-', '{REXUME}', 'report', 'agy', '--state-dir', '{}') or die $!;
        print $r '{input}'; close $r;
        open(my $done, '>', "$run.done") or die $!; close $done;
        sleep 600;"#,
            state.display()
        ),
    );
    std::fs::rename(bin.join("claude"), bin.join("agy")).unwrap();
    let perl = readable(dir.path(), "/usr/bin/perl");
    let mut server = Server::start(dir.path(), Some(&bin));
    let _daemon = Daemon::start(&server, &state);
    wait_until("the daemon's first epoch", WAIT, || {
        query::<i64>(&state, "SELECT id FROM epoch")
    });
    let (session, blocks, _) = agents(&server, &state, dir.path());
    for (block, flags) in blocks.iter().zip(["", " --server local"]) {
        let command = format!("{} {}/agy{flags}", perl.display(), bin.display());
        assert!(
            server
                .cli()
                .args(["send", "-s", &session, "-b", block, "--submit", &command])
                .status()
                .unwrap()
                .success()
        );
    }
    for (pid, _) in claude::runs(&runs, 2) {
        wait_until("both hooks to return", WAIT, || {
            runs.join(format!("{pid}.done")).exists().then_some(())
        });
    }
    assert_eq!(
        query::<i64>(&state, "SELECT COUNT(*) FROM occupant"),
        Some(1)
    );
    assert_eq!(
        query::<String>(&state, "SELECT block_lineage FROM occupant"),
        Some(blocks[0].clone())
    );
    // The status below takes the pane's recorded foreground, which the daemon records from Rex's
    // event, after the report.
    wait_until("the agent to be the recorded foreground", WAIT, || {
        query::<i64>(
            &state,
            "SELECT 1 FROM occupant o JOIN block b ON b.lineage = o.block_lineage
             WHERE b.fg_pid = o.pid",
        )
    });
    db(&state).execute("UPDATE block SET status='working',status_pid=fg_pid,status_name='perl' WHERE lineage=?1", [&blocks[0]]).unwrap();
    restart(&mut server, &state, &bin, 1, true);
    let resumed = claude::runs(&runs, 3);
    assert_eq!(resumed.len(), 3);
    assert!(
        resumed[2]
            .1
            .starts_with("--no-server\n--conversation=story\n-i\n[rexume "),
        "{resumed:?}"
    );
    assert_eq!(
        restores(&server, &state),
        [(blocks[0].clone(), "claimed".into(), Some("continue".into()))]
    );
}

use serde_json::json;
use tempfile::{NamedTempFile, TempDir};

use super::*;

const END_A: &str =
    r#"{"event":"permission_end","id":"a","outcome":"selected","option":"o1","by":"pane"}"#;
const ANSWER_A: &str = r#"{"outcome":"selected","option":"o1","by":"pane"}"#;

fn asked(id: &str) -> String {
    format!(r#"{{"event":"permission","id":"{id}","title":"Run a command"}}"#)
}

fn append(record: &mut NamedTempFile, lines: &[&str]) -> Result<()> {
    for line in lines {
        writeln!(record, "{line}")?;
    }
    Ok(())
}

/// The request an episode shows, its response, and why it ended.
type Episode = (Option<String>, Option<String>, Option<String>);

fn shown(store: &Store) -> Result<Vec<Episode>> {
    Ok(store
        .conn()
        .prepare(
            "SELECT input_request ->> 'id', input_response, end_reason FROM blocked_episode
             ORDER BY rowid",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn episode(request: Option<&str>, response: Option<&str>, ended: Option<&str>) -> Episode {
    let own = |text: Option<&str>| text.map(ToOwned::to_owned);
    (own(request), own(response), own(ended))
}

struct World {
    _dir: TempDir,
    record: NamedTempFile,
    store: Store,
    follow: Follow,
}

/// A worker whose turn waits on request `a`, blocked since just now.
fn waiting_on_a() -> Result<World> {
    let dir = tempfile::tempdir()?;
    let record = record(&[PROMPT, &asked("a")])?;
    let mut store = task_world(dir.path(), record.path(), None)?;
    let mut follow = Follow::default();
    follow.pass(&mut store, None)?;
    assert_eq!(shown(&store)?, [], "before the status");
    report(&store, "blocked", now_ms())?;
    follow.pass(&mut store, None)?;
    assert_eq!(shown(&store)?, [episode(Some("a"), None, None)]);
    assert_eq!(notices(&store)?, [pending("blocked")]);
    Ok(World {
        _dir: dir,
        record,
        store,
        follow,
    })
}

#[test]
fn a_block_that_outlasts_its_request_begins_another_episode_only_after_the_grace() -> Result<()> {
    for lasts in [true, false] {
        let World {
            _dir,
            mut record,
            mut store,
            mut follow,
        } = waiting_on_a()?;
        append(&mut record, &[END_A])?;
        follow.pass(&mut store, None)?;
        let first = episode(Some("a"), Some(ANSWER_A), Some("input_request_changed"));
        assert_eq!(shown(&store)?, std::slice::from_ref(&first));
        assert_eq!(notices(&store)?, [ended()]);
        assert_eq!(round(&store)?.0, "running");
        assert!(follow.deadline().is_some());
        if !lasts {
            report(&store, "working", now_ms())?;
            follow.pass(&mut store, None)?;
            assert!(follow.deadline().is_none());
        }
        let status = if lasts { "blocked" } else { "working" };
        report(&store, status, long_ago())?;
        age_ends(&store)?;
        follow.pass(&mut store, None)?;
        if lasts {
            assert_eq!(shown(&store)?, [first, episode(None, None, None)]);
            assert_eq!(notices(&store)?, [ended(), pending("blocked")]);
            assert_eq!(round(&store)?.0, "blocked");
        } else {
            assert_eq!(shown(&store)?, [first]);
        }
    }
    Ok(())
}

#[test]
fn a_request_after_a_block_without_one_begins_its_own_episode_at_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut record = record(&[PROMPT])?;
    let mut store = task_world(dir.path(), record.path(), None)?;
    let mut follow = Follow::default();
    report(&store, "blocked", long_ago())?;
    follow.pass(&mut store, None)?;
    assert_eq!(shown(&store)?, [episode(None, None, None)]);
    append(&mut record, &[&asked("a")])?;
    follow.pass(&mut store, None)?;
    assert_eq!(
        shown(&store)?,
        [
            episode(None, None, Some("input_request_changed")),
            episode(Some("a"), None, None)
        ]
    );
    assert_eq!(notices(&store)?, [ended(), pending("blocked")]);
    assert_eq!(round(&store)?.0, "blocked");
    Ok(())
}

#[test]
fn a_request_is_shown_only_when_the_worker_waited_on_it() -> Result<()> {
    let World {
        _dir,
        mut record,
        mut store,
        mut follow,
    } = waiting_on_a()?;
    append(&mut record, &[END_A])?;
    report(&store, "working", now_ms())?;
    follow.pass(&mut store, None)?;
    let first = episode(Some("a"), Some(ANSWER_A), Some("status_changed"));
    let ended = std::slice::from_ref(&first);
    assert_eq!(shown(&store)?, ended, "ended within the grace");

    let end_b = r#"{"event":"permission_end","id":"b","outcome":"cancelled"}"#;
    append(&mut record, &[&asked("b"), end_b])?;
    report(&store, "blocked", now_ms())?;
    follow.pass(&mut store, None)?;
    report(&store, "working", now_ms())?;
    follow.pass(&mut store, None)?;
    assert_eq!(shown(&store)?, [first], "answered before the status");
    Ok(())
}

fn tables(store: &Store) -> Result<String> {
    Ok(store.conn().query_row(
        "SELECT json_array(
           (SELECT json_group_array(json_array(id, kind, message, status_at, started_at, ended_at,
              end_reason, input_request, input_response)) FROM blocked_episode),
           (SELECT json_group_array(json_array(id, blocked_episode_id, state, note, attempts,
              superseded_at)) FROM notice),
           (SELECT json_group_array(json_array(state, finished_at)) FROM task_round))",
        [],
        |row| row.get(0),
    )?)
}

#[test]
fn a_restarted_daemon_replays_no_request() -> Result<()> {
    for between_rounds in [false, true] {
        let World {
            _dir,
            mut record,
            mut store,
            mut follow,
        } = waiting_on_a()?;
        if between_rounds {
            store.conn().execute_batch(
                "UPDATE task_round SET state = 'cancelled', finished_at = 1, acked_at = 1",
            )?;
        }
        append(&mut record, &[END_A, &asked("b")])?;
        follow.pass(&mut store, None)?;
        assert_eq!(
            shown(&store)?,
            [
                episode(Some("a"), Some(ANSWER_A), Some("input_request_changed")),
                episode(Some("b"), None, None)
            ]
        );
        assert_eq!(notices(&store)?, [ended(), pending("blocked")]);
        let before = tables(&store)?;
        let mut restarted = Follow::default();
        restarted.pass(&mut store, None)?;
        restarted.pass(&mut store, None)?;
        assert_eq!(tables(&store)?, before);
    }
    Ok(())
}

#[test]
fn an_answer_just_before_the_worker_s_pane_closes_is_kept() -> Result<()> {
    for between_rounds in [false, true] {
        let World {
            _dir,
            mut record,
            mut store,
            mut follow,
        } = waiting_on_a()?;
        if between_rounds {
            store.conn().execute_batch(
                "UPDATE task_round SET state = 'cancelled', finished_at = 1, acked_at = 1",
            )?;
            follow.pass(&mut store, None)?;
        }
        append(&mut record, &[END_A])?;
        let tx = store.write()?;
        block_gone(&tx, "b")?;
        tx.commit()?;
        follow.pass(&mut store, None)?;
        assert_eq!(
            shown(&store)?,
            [episode(Some("a"), Some(ANSWER_A), Some("pane_closed"))]
        );
    }
    Ok(())
}

#[test]
fn a_shown_task_holds_the_request_its_worker_waits_on() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let request = json!({
        "type": "permission", "id": "a", "title": "Run a command", "kind": "execute",
        "input_preview": "cargo test", "options": [{ "id": "o1", "name": "Allow once" }],
    });
    let mut line = request.clone();
    line["event"] = json!("permission");
    let record = record(&[PROMPT, &line.to_string()])?;
    let mut store = task_world(dir.path(), record.path(), None)?;
    report(&store, "blocked", now_ms())?;
    Follow::default().pass(&mut store, None)?;
    let task = crate::task::shown(store.conn(), store.dir(), "i1", "t", None)?;
    for field in ["blocked", "worker_blocked"] {
        assert_eq!(task[field]["input_request"], request, "{field}");
    }
    Ok(())
}

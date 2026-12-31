//! Each text starts with its token, the only part of a prompt that Claude Code's turn hook and the
//! omp extension record.

use anyhow::{Result, bail};

use super::{Due, Kind};
use crate::runtime;

pub(super) fn finished(due: &Due, unread: Option<usize>) -> Result<String> {
    let Due {
        notice,
        task,
        title,
        round,
        round_state,
        note,
        interactive,
        ..
    } = due;
    let (Some(round), Some(round_state)) = (round, round_state.as_deref()) else {
        bail!("finished notice {notice} names no round");
    };
    let token = runtime::token(notice);
    let unread = unread.map_or_else(String::new, |n| {
        format!(
            " The worker had {}. Check `unread` and the pane before taking a turn. \
             It may be a reply to the user.",
            turns(n)
        )
    });
    let watched = if *interactive {
        format!(
            " Until you run `rexume task release {task}`, Rexume keeps telling you when the \
             worker is blocked or has unread turns, also between rounds."
        )
    } else {
        String::new()
    };
    Ok(if round_state == "completed" {
        format!(
            "{token} Worker task \"{title}\" finished round {round}. Read the result with \
             `rexume task show {task} --round {round}`, then acknowledge the round with \
             `rexume task ack {task} --round {round}`.{unread}{watched}"
        )
    } else {
        let reason = note.as_ref().map_or(String::new(), |n| format!(" ({n})"));
        format!(
            "{token} Worker task \"{title}\" ended round {round} as {round_state}{reason}. \
             Check the round with \
             `rexume task show {task} --round {round}`. Once handled, acknowledge it with \
             `rexume task ack {task} --round {round}`.\
             {unread}{watched}"
        )
    })
}

/// The request, pane or round can change while the prompt waits in the owner's queue.
pub(super) fn activity(due: &Due, unread: Option<usize>) -> String {
    let token = runtime::token(&due.notice);
    let event = match (due.kind, unread) {
        (Kind::Unread, Some(n)) => format!("had {}", turns(n)),
        (_, Some(n)) => format!("reported a block and {}", turns(n)),
        (_, None) => "reported a block".to_owned(),
    };
    format!(
        "{token} Worker task \"{}\" {event}. Check `rexume task list {}` for current work. \
         Only answer a current `worker_blocked` request. Judge it on its own. \
         Check the pane for user activity before using keys or acting between rounds.",
        due.title, due.task
    )
}

fn turns(n: usize) -> String {
    format!("{n} unread turn{}", if n == 1 { "" } else { "s" })
}

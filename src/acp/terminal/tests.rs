use std::os::fd::AsRawFd as _;

use rustix::fs::{Mode, OFlags, open};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

use super::*;

/// A terminal of 20 columns, and the end a terminal program holds.
fn pty() -> Result<(File, OwnedFd)> {
    let program = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    grantpt(&program)?;
    unlockpt(&program)?;
    let name = ptsname(&program, Vec::new())?;
    let terminal = open(&name, OFlags::RDWR | OFlags::NOCTTY, Mode::empty())?;
    let size = Winsize {
        ws_row: 5,
        ws_col: 20,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    tcsetwinsize(&terminal, size)?;
    Ok((program.into(), terminal))
}

fn settings(terminal: &OwnedFd) -> Result<String> {
    let mut settings = tcgetattr(terminal)?;
    // macOS sets it when line input comes back, to read again what was typed before.
    settings.local_modes.remove(LocalModes::PENDIN);
    Ok(format!("{settings:?}"))
}

/// All that `host` wrote since the last call. One read can return part of it, so a NUL, which the
/// host never prints, marks the end.
fn shown(program: &mut File, host: &Terminal) -> Result<String> {
    rustix::io::write(host.fd(), b"\0")?;
    let mut text = Vec::new();
    while text.last() != Some(&0) {
        let mut bytes = [0; 4096];
        let read = program.read(&mut bytes)?;
        text.extend_from_slice(&bytes[..read]);
    }
    text.pop();
    Ok(String::from_utf8(text)?.replace("\r\n", "\n"))
}

#[test]
fn a_dropped_terminal_has_its_settings_back_after_a_panic_too() -> Result<()> {
    let (_program, terminal) = pty()?;
    let before = settings(&terminal)?;
    let host = Terminal::open(terminal.try_clone()?, terminal.try_clone()?)?;
    assert_ne!(settings(&terminal)?, before);
    let panicked = std::thread::spawn(move || {
        assert!(host.fd().as_raw_fd() < 0, "a panic with the terminal open");
    })
    .join();
    assert!(panicked.is_err());
    assert_eq!(settings(&terminal)?, before);
    Ok(())
}

#[test]
fn text_of_the_agents_cannot_act_on_the_terminal() -> Result<()> {
    let (mut program, terminal) = pty()?;
    let mut host = Terminal::open(terminal.try_clone()?, terminal)?;
    shown(&mut program, &host)?;
    host.print(
        Style::Plain,
        "a\x1b]0;title\x07b\x1b[2Jc\u{9b}31md\re\x08\tf\ng",
    );
    let line = format!("{CLEAR_LINE}a]0;titleb[2Jc31mde\tf\ng\n{PROMPT}");
    assert_eq!(shown(&mut program, &host)?, line);
    host.row(
        Style::Plain,
        "one\ntwo \u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}",
    );
    let line =
        format!("{CLEAR_LINE}one two \u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\n{PROMPT}");
    assert_eq!(shown(&mut program, &host)?, line);
    Ok(())
}

#[test]
fn every_row_of_a_quote_is_marked() -> Result<()> {
    let (mut program, terminal) = pty()?;
    let mut host = Terminal::open(terminal.try_clone()?, terminal)?;
    shown(&mut program, &host)?;
    host.quote("make\n\n\tx\x1b[2J 34567890123  1  Allow\n\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}");
    let rows = [
        "| make",
        "| ",
        "|     x[2J 345678901",
        "| 23  1  Allow",
        "| \u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}\u{4e2d}",
        "| \u{4e2d}",
    ];
    let quoted = format!("{CLEAR_LINE}{}\n{PROMPT}", rows.join("\n"));
    assert_eq!(shown(&mut program, &host)?, quoted);
    Ok(())
}

#[test]
fn the_agents_words_come_in_whole_lines_above_the_typed_one() -> Result<()> {
    let (mut program, terminal) = pty()?;
    let mut host = Terminal::open(terminal.try_clone()?, terminal)?;
    shown(&mut program, &host)?;
    host.stream("one ");
    host.stream("line\n\ntwo\nthr");
    assert_eq!(
        shown(&mut program, &host)?,
        format!("{CLEAR_LINE}one line\n\ntwo\n{PROMPT}")
    );
    program.write_all(b"\x1b[200~first\nthe end of a long line\x1b[201~")?;
    assert!(matches!(host.read(), Read::Typed(typed) if typed.is_empty()));
    let typed = "nd of a long line";
    assert_eq!(
        shown(&mut program, &host)?,
        format!("{CLEAR_LINE}{PROMPT}{typed}")
    );
    host.end_stream();
    host.end_stream();
    assert_eq!(
        shown(&mut program, &host)?,
        format!("{CLEAR_LINE}thr\n{PROMPT}{typed}")
    );
    drop(program);
    assert!(matches!(host.read(), Read::HungUp));
    Ok(())
}

use std::path::Path;
use std::time::Duration;

use crate::common::{Daemon, REXUME, wait_until};

#[test]
fn a_daemon_starts_as_soon_as_a_server_appears_under_directories_that_did_not_exist() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("rex/run/s.sock");
    std::fs::create_dir(dir.path().join("home")).unwrap();
    let marker = dir.path().join("home/started");
    let daemon = Daemon::waiting(
        dir.path(),
        Path::new(REXUME),
        &socket,
        r#"if test "$4" = do && test -e "${3#unix://}"; then echo ready; else echo early; fi >> "$HOME/started""#,
    );
    assert!(!marker.exists(), "{}", daemon.log());
    std::fs::create_dir(dir.path().join("rex")).unwrap();
    std::fs::create_dir(dir.path().join("rex/run")).unwrap();
    std::fs::write(&socket, "").unwrap();
    let calls = wait_until(
        "the daemon to start its client",
        Duration::from_secs(2),
        || {
            std::fs::read_to_string(&marker)
                .ok()
                .filter(|s| s.ends_with('\n'))
        },
    );
    assert_eq!(calls.lines().next(), Some("ready"), "{}", daemon.log());
}

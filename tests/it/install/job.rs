use std::process::{Command, Stdio};
use std::time::Duration;

use super::{Home, SERVER, manager};
use crate::common::{REXUME, Running, wait_until};

impl Home {
    /// Runs a daemon until it has refreshed what install wrote, which it does before it opens its
    /// database.
    fn start_daemon(&self, extra: &[&str]) {
        let db = self.home().join(".local/state/rexume/state.db");
        let _ = std::fs::remove_file(&db);
        let _daemon = Running(
            Command::new(REXUME)
                .args(["daemon", "--rex", "/opt/rex/bin/rex", "--server", SERVER])
                .args(extra)
                .env_clear()
                .env("HOME", self.home())
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.home().join("bin").display()),
                )
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        wait_until(
            "the daemon to open its database",
            Duration::from_secs(10),
            || db.exists().then_some(()),
        );
    }
}

#[test]
fn the_daemon_rewrites_the_definition_of_its_own_job_and_install_loads_it() {
    let home = Home::new();
    home.install(SERVER);
    let definition = manager::definition(&home.home());
    let current = std::fs::read_to_string(&definition).unwrap();
    let theme = [
        "--theme-foreground",
        "#ffffff",
        "--theme-background",
        "#000000",
    ];
    manager::outdate(&home.home(), &theme);
    let tool = home.home().join("bin").join(manager::TOOL);
    manager::reload(&tool, home.dir.path(), &home.home());
    let outdated = std::fs::read_to_string(&definition).unwrap();

    home.start_daemon(&[]);
    assert_eq!(
        std::fs::read_to_string(&definition).unwrap(),
        outdated,
        "a daemon that runs another command is not the job"
    );
    home.start_daemon(&theme);
    assert_eq!(std::fs::read_to_string(&definition).unwrap(), current);

    assert_eq!(home.install(SERVER)[manager::KEY], "updated");
    assert_eq!(home.install(SERVER)[manager::KEY], "unchanged");
}

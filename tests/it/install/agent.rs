use super::*;

#[test]
fn one_agent_is_removed_and_set_up_again_while_the_job_keeps_running() {
    let home = Home::new();
    home.install(SERVER);
    let pi = home.home().join(".pi/agent/extensions/rexume.ts");

    let removed = home.run(&["uninstall", "--agent", "pi"]);
    let removed = outcomes(&removed);
    assert_eq!(removed[2], ("removed", None));
    let others = [0, 1, 3, 4, 5].map(|i| removed[i]);
    assert!(others.iter().all(|o| *o == ("kept", Some("not selected"))));
    assert!(!pi.exists());

    let again = home.install(SERVER);
    let again = outcomes(&again);
    let note = "disabled by `rexume uninstall --agent pi`";
    assert_eq!(again[2], ("skipped", Some(note)));
    assert!(again[3..].iter().all(|o| *o == ("unchanged", None)));
    assert!(!pi.exists(), "an install of every agent leaves it out");

    let enabled = home.run(&["install", "--agent", "pi"]);
    let enabled = outcomes(&enabled);
    assert_eq!(enabled[2], ("created", None));
    let others = [0, 1, 3, 4, 5].map(|i| enabled[i]);
    assert!(
        others
            .iter()
            .all(|o| *o == ("skipped", Some("not selected")))
    );
    assert!(pi.exists());
    assert_eq!(home.starts_and_stops(), (1, 0));

    home.run(&["uninstall"]);
    assert!(
        !home
            .home()
            .join(".local/state/rexume/integrations.json")
            .exists(),
        "uninstall forgets which agents were disabled"
    );
}

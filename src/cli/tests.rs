use clap::CommandFactory;

use super::*;

#[test]
fn verify_cli() {
    Args::command().debug_assert();
}

#[test]
fn every_argument_is_documented() {
    fn walk(cmd: &clap::Command, path: &str, out: &mut Vec<String>) {
        let name = if path.is_empty() {
            cmd.get_name().to_owned()
        } else {
            format!("{path} {}", cmd.get_name())
        };
        for arg in cmd.get_arguments() {
            let id = arg.get_id();
            if id == "help" || id == "version" {
                continue;
            }
            let help = arg.get_help().map(ToString::to_string).unwrap_or_default();
            if help.is_empty() {
                out.push(format!("{name}: {id} has no help"));
            }
            if help.ends_with('.') {
                out.push(format!("{name}: {id} help ends with a period"));
            }
            if arg.get_action().takes_values() && arg.get_value_names().is_none() {
                out.push(format!("{name}: {id} has no value_name"));
            }
            if let Some(long) = arg.get_long()
                && !long.split('-').all(|word| {
                    !word.is_empty()
                        && word
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                })
            {
                out.push(format!("{name}: --{long} is not kebab-case"));
            }
        }
        if cmd.get_name() != "help" && cmd.get_about().is_none_or(|a| a.to_string().is_empty()) {
            out.push(format!("{name}: no about"));
        }
        for sub in cmd.get_subcommands() {
            walk(sub, &name, out);
        }
    }
    let mut problems = Vec::new();
    walk(&Args::command(), "", &mut problems);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn examples_parse() {
    for text in [EXAMPLES, task::EXAMPLES] {
        for line in text
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("rexume "))
        {
            let argv = shlex::split(line).unwrap();
            Args::command()
                .try_get_matches_from(argv)
                .unwrap_or_else(|e| panic!("{line}: {e}"));
        }
    }
}

#[test]
fn help_fits_in_100_columns() {
    fn check(cmd: &mut clap::Command, out: &mut Vec<String>) {
        let text = cmd.render_long_help().to_string();
        for line in text.lines().filter(|l| l.chars().count() > 100) {
            out.push(format!("{}: {line}", cmd.get_name()));
        }
        for sub in cmd.get_subcommands_mut() {
            check(sub, out);
        }
    }
    let mut problems = Vec::new();
    check(&mut Args::command().term_width(100), &mut problems);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_theme_colors_an_earlier_job_passes_are_accepted() {
    for command in ["install", "daemon"] {
        let parsed = Args::command().try_get_matches_from([
            "rexume",
            command,
            "--theme-foreground",
            "#ffffff",
            "--theme-background",
            "#000000",
        ]);
        assert!(parsed.is_ok(), "{command}");
    }
}

#[test]
fn an_empty_worker_is_a_usage_error() {
    let parsed = Args::command()
        .try_get_matches_from(["rexume", "task", "add", "--worker", "", "--title", "t"]);
    assert_eq!(
        parsed.unwrap_err().kind(),
        clap::error::ErrorKind::InvalidValue
    );
}

#[test]
fn an_acp_agent_is_a_workers_command_with_its_own_separator() {
    let start = "rexume task start --key k --title t --interactive -- \
                 rexume acp 'Review the diff' -- qwen --acp";
    let Command::Task {
        command: task::Command::Start { command, .. },
        ..
    } = Args::try_parse_from(shlex::split(start).unwrap())
        .unwrap()
        .command
    else {
        panic!("{start}");
    };
    let Command::Acp {
        prompt, command, ..
    } = Args::try_parse_from(command).unwrap().command
    else {
        panic!("{start}");
    };
    assert_eq!(prompt.as_deref(), Some("Review the diff"));
    assert_eq!(command, ["qwen", "--acp"]);
}

#[test]
fn remote_start_requires_the_whole_route() {
    let args = [
        "rexume",
        "task",
        "start",
        "--key",
        "run",
        "--title",
        "review",
        "--interactive",
        "--host",
        "executor",
        "--channel-session",
        "session:00000000-0000-0000-0000-000000000001",
        "--cwd",
        "/work",
        "--revision",
        "1111111111111111111111111111111111111111",
        "--keep-pane",
        "--",
        "pi",
        "review",
    ];
    assert!(Args::try_parse_from(args).is_ok());
    for absent in ["--host", "--channel-session", "--cwd", "--revision"] {
        let mut incomplete = args.to_vec();
        let Some(index) = incomplete.iter().position(|s| *s == absent) else {
            panic!("no {absent}")
        };
        incomplete.drain(index..index + 2);
        assert!(Args::try_parse_from(incomplete).is_err(), "{absent}");
    }
}

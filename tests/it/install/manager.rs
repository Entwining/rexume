use std::path::Path;

/// launchd's `bootout` only sends the job `SIGTERM`; the job stays loaded until its process exits,
/// and `bootstrap` fails while it is loaded.
#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub const KEY: &str = "launch_agent";
    pub const NAME_KEY: &str = "launch_agent_label";
    pub const NAME: &str = "io.github.entwining.rexume";
    pub const TOOL: &str = "launchctl";
    /// The fake job's shell: `/bin/sh` runs macOS's own `bash`, whose environment it hides.
    pub const SHELL: &str = "/bin/bash";
    pub const STARTS: &[&str] = &["bootstrap"];
    pub const STOPS: &[&str] = &["bootout"];

    pub fn definition(home: &Path) -> PathBuf {
        home.join(format!("Library/LaunchAgents/{NAME}.plist"))
    }

    pub fn quoted(word: &str) -> String {
        format!("<string>{word}</string>")
    }

    /// The definition as install wrote it in 0.1.11 with theme colors: `extra` after the command,
    /// and no `REXUME_JOB_DEFINITION`.
    pub fn outdate(home: &Path, extra: &[&str]) {
        let mut plist = plist::Value::from_file(definition(home)).unwrap();
        let dict = plist.as_dictionary_mut().unwrap();
        let args = dict.get_mut("ProgramArguments").unwrap();
        let args = args.as_array_mut().unwrap();
        args.extend(extra.iter().map(|arg| plist::Value::from(*arg)));
        let env = dict.get_mut("EnvironmentVariables").unwrap();
        env.as_dictionary_mut()
            .unwrap()
            .remove("REXUME_JOB_DEFINITION");
        plist.to_file_xml(definition(home)).unwrap();
    }

    /// Loads the job again from the definition on disk, as the next login does.
    pub fn reload(tool: &Path, dir: &Path, home: &Path) {
        let run =
            |args: &[&OsStr]| assert!(Command::new(tool).args(args).status().unwrap().success());
        run(&[OsStr::new("bootout"), OsStr::new(NAME)]);
        while dir.join("loaded").exists() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        run(&[
            OsStr::new("bootstrap"),
            OsStr::new("gui"),
            definition(home).as_os_str(),
        ]);
    }

    pub fn script(dir: &Path, _home: &Path) -> String {
        format!(
            r#"#!/bin/sh
cd '{dir}'
echo "$*" >> calls.log
case "$1" in
  print) test -e loaded && printf '\tpid = %s\n' "$(cat loaded)" ;;
  bootstrap)
    if test -e loaded; then echo 'Bootstrap failed: 5: Input/output error' >&2; exit 5; fi
    REXUME_JOB_DEFINITION=$(plutil -extract EnvironmentVariables.REXUME_JOB_DEFINITION raw "$3" 2>/dev/null) \
      ./job loaded < /dev/null > /dev/null 2>&1 &
    until test -e loaded; do sleep 0.01; done ;;
  bootout)
    if test -e fail-stop; then rm fail-stop; echo 'Boot-out failed: 5: Input/output error' >&2; exit 5; fi
    kill -TERM "$(cat loaded)" ;;
esac
"#,
            dir = dir.display()
        )
    }
}

/// systemd's `stop` returns once the job has exited, a service waiting to restart shows as
/// `activating`, and one at its start limit stays failed and refuses starts until `reset-failed`.
#[cfg(target_os = "linux")]
mod platform {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub const KEY: &str = "systemd_unit";
    pub const NAME_KEY: &str = "systemd_unit_name";
    pub const NAME: &str = "rexume.service";
    pub const TOOL: &str = "systemctl";
    pub const SHELL: &str = "/bin/sh";
    pub const STARTS: &[&str] = &["enable"];
    pub const STOPS: &[&str] = &["stop", "disable"];

    pub fn definition(home: &Path) -> PathBuf {
        home.join(".config/systemd/user").join(NAME)
    }

    pub fn quoted(word: &str) -> String {
        format!("\"{word}\"")
    }

    /// The definition as install wrote it in 0.1.11 with theme colors: `extra` after the command,
    /// and no `REXUME_JOB_DEFINITION`.
    pub fn outdate(home: &Path, extra: &[&str]) {
        let unit = std::fs::read_to_string(definition(home)).unwrap();
        let unit: String = unit
            .lines()
            .filter(|line| !line.contains("REXUME_JOB_DEFINITION"))
            .map(|line| match line.strip_prefix("ExecStart=") {
                Some(command) => {
                    let extra = extra.iter().map(|arg| format!(" \"{arg}\""));
                    format!("ExecStart={command}{}\n", extra.collect::<String>())
                }
                None => format!("{line}\n"),
            })
            .collect();
        std::fs::write(definition(home), unit).unwrap();
    }

    /// Loads the job again from the definition on disk, as the next login does.
    pub fn reload(tool: &Path, _dir: &Path, _home: &Path) {
        for args in [&["stop", NAME][..], &["daemon-reload"], &["enable", NAME]] {
            let status = Command::new(tool)
                .arg("--user")
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    pub fn script(dir: &Path, home: &Path) -> String {
        format!(
            r#"#!/bin/sh
cd '{dir}'
unit='{unit}'
test "$1" = --user || exit 2
shift
echo "$*" >> calls.log
if test -e no-manager; then echo 'Failed to connect to user scope bus' >&2; exit 1; fi
start() {{
  if test -e start-limit; then echo 'Job for rexume.service failed.' >&2; exit 1; fi
  test -e loaded && return
  REXUME_JOB_DEFINITION=$(sed -n 's/^Environment="REXUME_JOB_DEFINITION=\(.*\)"$/\1/p' read) \
    ./job loaded < /dev/null > /dev/null 2>&1 &
  until test -e loaded; do sleep 0.01; done
}}
stop() {{
  if test -e fail-stop; then rm fail-stop; echo 'Job for rexume.service failed.' >&2; exit 1; fi
  rm -f restarting
  test -e loaded || return 0
  kill -TERM "$(cat loaded)"
  while test -e loaded; do sleep 0.01; done
}}
case "$1" in
  show)
    if test -e read; then echo LoadState=loaded; else echo LoadState=not-found; fi
    if test -e loaded; then echo ActiveState=active
    elif test -e restarting; then echo ActiveState=activating
    elif test -e start-limit; then echo ActiveState=failed
    else echo ActiveState=inactive; fi
    if test -e enabled; then echo UnitFileState=enabled; else echo UnitFileState=; fi
    if test -e loaded; then echo "MainPID=$(cat loaded)"; else echo MainPID=0; fi
    if test -e read -o -e "$unit" && ! cmp -s read "$unit"
    then echo NeedDaemonReload=yes; else echo NeedDaemonReload=no; fi ;;
  daemon-reload) if test -e "$unit"; then cp "$unit" read; else rm -f read; fi ;;
  enable)
    test -e read || {{ echo 'Unit file rexume.service does not exist.' >&2; exit 1; }}
    touch enabled; start ;;
  disable) rm -f enabled; stop ;;
  stop) stop ;;
  reset-failed)
    test -e enabled -o -e start-limit || {{ echo 'Unit rexume.service not loaded.' >&2; exit 1; }}
    rm -f start-limit ;;
  *) exit 2 ;;
esac
"#,
            dir = dir.display(),
            unit = definition(home).display()
        )
    }
}

pub use platform::{
    KEY, NAME, NAME_KEY, SHELL, STARTS, STOPS, TOOL, definition, outdate, quoted, reload, script,
};

pub fn calls(dir: &Path, verbs: &[&str]) -> usize {
    std::fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            line.split(' ')
                .next()
                .is_some_and(|verb| verbs.contains(&verb))
        })
        .count()
}

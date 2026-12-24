use std::io::ErrorKind;
use std::path::PathBuf;

use super::claude_plugin::refresh as refresh_claude_plugin;
use super::hook::refresh_claude_hooks;
use super::*;

fn read(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

#[test]
fn another_path_to_rexume_is_the_same_hook() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let target = Ok(path.clone());
    let other = json!({ "hooks": [{ "type": "command", "command": "other", "timeout": 5 }] });
    let installed = json!({ "hooks": [{ "type": "command",
        "command": "/opt/homebrew/bin/rexume report claude", "timeout": 5 }] });
    let hooks = json!({ "SessionStart": [other, installed], "UserPromptSubmit": [installed],
        "Stop": [installed], "StopFailure": [installed] });
    std::fs::write(&path, json!({ "hooks": hooks }).to_string())?;
    let hook = json!({ "type": "command", "command": "rexume report claude", "timeout": 5 });
    assert_eq!(
        add_hook(
            &Dirs::new(dir.path()),
            &target,
            "claude",
            &CLAUDE_EVENTS,
            &hook
        )?
        .0,
        "unchanged"
    );
    assert_eq!(remove_hook(&target, "claude", &CLAUDE_EVENTS)?.0, "removed");
    assert_eq!(
        read(&path)?,
        json!({ "hooks": { "SessionStart": [other], "UserPromptSubmit": [], "Stop": [],
            "StopFailure": [] } })
    );
    assert_eq!(remove_hook(&target, "claude", &CLAUDE_EVENTS)?.0, "absent");
    Ok(())
}

#[test]
fn the_daemon_adds_the_turn_hooks_an_earlier_install_left_out() -> Result<()> {
    let home = tempfile::tempdir()?;
    let dirs = Dirs::new(home.path());
    let path = Targets::new(&dirs).claude.unwrap();
    assert_eq!(refresh_claude_hooks(&dirs)?, "absent");
    std::fs::create_dir_all(path.parent().unwrap())?;
    let other = json!({ "hooks": [{ "type": "command", "command": "other" }] });
    std::fs::write(&path, json!({ "hooks": { "Stop": [other] } }).to_string())?;
    assert!(missing_claude_hooks(&dirs)?.is_empty());
    assert_eq!(refresh_claude_hooks(&dirs)?, "absent");
    let command = "/opt/homebrew/bin/rexume report claude";
    let hook = json!({ "type": "command", "command": command, "timeout": 5 });
    std::fs::write(
        &path,
        json!({ "model": "m", "hooks": { "SessionStart": [{ "hooks": [hook] }],
            "Stop": [other] } })
        .to_string(),
    )?;
    assert_eq!(
        missing_claude_hooks(&dirs)?,
        ["UserPromptSubmit", "Stop", "StopFailure"]
    );
    assert_eq!(refresh_claude_hooks(&dirs)?, "created");
    assert!(missing_claude_hooks(&dirs)?.is_empty());
    assert_eq!(refresh_claude_hooks(&dirs)?, "unchanged");
    let ours = json!({ "hooks": [hook] });
    assert_eq!(
        read(&path)?,
        json!({ "model": "m", "hooks": { "SessionStart": [ours], "Stop": [other, ours],
            "UserPromptSubmit": [ours], "StopFailure": [ours] } })
    );
    Ok(())
}

#[test]
fn a_runtime_that_is_not_set_up_gets_no_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(".codex/hooks.json");
    let (value, note) = add_hook(
        &Dirs::new(dir.path()),
        &Ok(path.clone()),
        "codex",
        &CODEX_EVENTS,
        &json!({}),
    )?;
    assert_eq!(value, "skipped");
    assert_eq!(note.as_deref(), Some("`~/.codex` does not exist"));
    assert!(!path.exists());
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn the_plist_round_trips_through_its_parsed_form() -> Result<()> {
    let install = Install {
        exe: "/opt/homebrew/bin/rexume".into(),
        rex: "/Applications/Rex.app/Contents/MacOS/rex".into(),
        server: "unix:///tmp/a%20b/server.sock".into(),
        path: "/usr/bin:/bin".into(),
        env: vec![("PI_CODING_AGENT_DIR".into(), "/u/.config/pi/agent".into())],
    };
    let (wanted, _) = launch_agent::plist(&install, Path::new("/tmp/rexume & co.log"))?;
    let env = wanted
        .as_dictionary()
        .and_then(|d| d.get("EnvironmentVariables"))
        .and_then(plist::Value::as_dictionary)
        .unwrap();
    assert_eq!(
        env.get("PI_CODING_AGENT_DIR")
            .and_then(plist::Value::as_string),
        Some("/u/.config/pi/agent"),
        "the daemon reads the directories install wrote to"
    );
    let mut bytes = Vec::new();
    wanted.to_writer_xml(&mut bytes)?;
    assert_eq!(plist::Value::from_reader_xml(bytes.as_slice())?, wanted);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn the_unit_quotes_what_systemd_would_expand() {
    let install = Install {
        exe: "/opt/my $apps/rexume".into(),
        rex: r#"/opt/"rex"\bin/rex"#.into(),
        server: "unix:///tmp/a%20b/$HOME.sock".into(),
        path: "/opt/100%/bin:$PATH".into(),
        env: vec![("PI_CODING_AGENT_DIR".into(), r#"/u/"pi"\agent"#.into())],
    };
    let (unit, _) = systemd_unit::unit(&install);
    let line = |key: &str| {
        unit.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
    };
    assert_eq!(
        line("ExecStart="),
        r#""/opt/my $apps/rexume" "daemon" "--rex" "/opt/\"rex\"\\bin/rex" "--server" "unix:///tmp/a%%20b/$$HOME.sock""#
    );
    assert_eq!(line("Environment="), r#""PATH=/opt/100%%/bin:$PATH""#);
    let env: Vec<String> = unit
        .lines()
        .filter_map(|line| systemd_unit::unquote(line.strip_prefix("Environment=")?))
        .collect();
    assert_eq!(
        env[..2],
        [
            "PATH=/opt/100%/bin:$PATH",
            r#"PI_CODING_AGENT_DIR=/u/"pi"\agent"#
        ],
        "the daemon reads back the values install wrote"
    );
}

struct FakeClaude {
    home: tempfile::TempDir,
    path: String,
    calls: PathBuf,
}

impl FakeClaude {
    fn new(status: i32) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir()?;
        std::fs::create_dir(home.path().join(".claude"))?;
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin)?;
        let calls = home.path().join("calls");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\necho refused >&2\nexit {status}\n",
            calls.display()
        );
        std::fs::write(bin.join("claude"), script)?;
        std::fs::set_permissions(bin.join("claude"), PermissionsExt::from_mode(0o755))?;
        let path = bin.to_string_lossy().into_owned();
        Ok(Self { home, path, calls })
    }

    fn settings(&self, value: &Value) -> Result<()> {
        Ok(std::fs::write(
            Targets::new(&Dirs::new(self.home.path())).claude.unwrap(),
            value.to_string(),
        )?)
    }

    fn calls(&self) -> Result<Vec<String>> {
        let calls = match std::fs::read_to_string(&self.calls) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let _ = std::fs::remove_file(&self.calls);
        Ok(calls)
    }

    fn plugin_dir(&self) -> PathBuf {
        self.home.path().join(".local/share/rexume/claude-plugin")
    }
}

#[test]
fn install_registers_the_plugin_once_and_uninstall_removes_it() -> Result<()> {
    let claude = FakeClaude::new(0)?;
    let home = claude.home.path();
    let dir = claude.plugin_dir();
    let (value, note) = claude_plugin::install(&Dirs::new(home), &claude.path)?;
    assert_eq!((value, note), ("created", None));
    assert_eq!(
        claude.calls()?,
        [
            format!("plugin marketplace add {}", dir.display()),
            "plugin install rexume@rexume".to_owned()
        ]
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("hooks/rexume.ts"))?,
        crate::runtime::claude::PLUGIN
    );

    let registered = |enabled: bool| {
        json!({ "extraKnownMarketplaces": { "rexume": {} },
            "enabledPlugins": { "rexume@rexume": enabled } })
    };
    claude.settings(&registered(true))?;
    assert_eq!(
        claude_plugin::install(&Dirs::new(home), &claude.path)?,
        ("unchanged", None)
    );
    claude.settings(&registered(false))?;
    assert_eq!(
        claude_plugin::install(&Dirs::new(home), &claude.path)?,
        ("unchanged", Some("disabled in Claude Code".to_owned()))
    );
    assert_eq!(claude.calls()?, Vec::<String>::new());

    assert_eq!(
        claude_plugin::uninstall(&Dirs::new(home), &claude.path)?,
        "removed"
    );
    assert_eq!(
        claude.calls()?,
        [
            "plugin uninstall rexume@rexume",
            "plugin marketplace remove rexume"
        ]
    );
    assert!(!dir.exists());
    claude.settings(&json!({}))?;
    assert_eq!(
        claude_plugin::uninstall(&Dirs::new(home), &claude.path)?,
        "absent"
    );
    assert_eq!(claude.calls()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn install_skips_the_plugin_without_claude_and_reports_its_failure() -> Result<()> {
    let claude = FakeClaude::new(1)?;
    let home = claude.home.path();
    assert_eq!(
        claude_plugin::install(&Dirs::new(home), "/nonexistent")?,
        ("skipped", Some("`claude` is not on `PATH`".to_owned()))
    );
    assert!(!claude.plugin_dir().exists());
    let failed = claude_plugin::install(&Dirs::new(home), &claude.path).unwrap_err();
    assert!(format!("{failed:#}").contains("refused"), "{failed:#}");
    assert!(!claude.plugin_dir().exists());

    std::fs::remove_dir_all(home.join(".claude"))?;
    assert_eq!(
        claude_plugin::install(&Dirs::new(home), &claude.path)?,
        ("skipped", Some("`~/.claude` does not exist".to_owned()))
    );
    assert!(!claude.plugin_dir().exists());
    Ok(())
}

#[test]
fn the_daemon_refreshes_only_a_plugin_install_wrote() -> Result<()> {
    let claude = FakeClaude::new(0)?;
    let home = claude.home.path();
    assert_eq!(refresh_claude_plugin(&Dirs::new(home))?, "absent");
    assert!(
        !claude.plugin_dir().exists(),
        "a removed plugin is not written back"
    );
    claude_plugin::install(&Dirs::new(home), &claude.path)?;
    let module = claude.plugin_dir().join("hooks/rexume.ts");
    std::fs::write(&module, "// an older version\n")?;
    assert_eq!(refresh_claude_plugin(&Dirs::new(home))?, "updated");
    assert_eq!(
        std::fs::read_to_string(&module)?,
        crate::runtime::claude::PLUGIN
    );
    assert_eq!(refresh_claude_plugin(&Dirs::new(home))?, "unchanged");
    Ok(())
}

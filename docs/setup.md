# Set up Rexume

Rexume runs on the machine that runs the Rex server. On macOS, it needs macOS 15 or later and the Rex app, and is developed on Apple Silicon. On Linux, it needs Linux 5.3 or later on x86_64 or arm64 and runs as a systemd user service. Installing its hooks and job needs the Rex CLI, `rex`, on `PATH`.

Rexume needs Rex's own session restore, and `rexume report` and Rexume's skill pass a pane's block ID where Rex takes a session, so Rexume needs the Rex server 0.1.0-preview.23 or later on macOS and Linux. An earlier server refuses the block ID, and the hooks then record no conversation to reopen, so upgrade Rex before Rexume, and its CLI with it. The guide Rexume's skill prints also uses commands that need [Rex Server & CLI 1.0.2-preview.1](https://www.superlogical.com/rex/changelog#server-1.0.2-preview.1) or later. On macOS, the server is the one the Rex app runs, and the app's own version does not show the server's: `rex server status` shows the running server's version, and `rex version` the CLI's. The first restart after upgrading from a Rex server without session restore brings nothing back, because that server saved nothing.

Antigravity CLI 1.6.2 is the earliest version tested with the [standalone `agy` TUI](usage.md#antigravity-cli). Start it once before installing the hooks. Keep `agy` on the `PATH` you use for install so the daemon can deliver messages.

OpenCode conversations need OpenCode 2.3 or later.

The Claude Code plugin needs Claude Code 2.1.326 or later. An older one does not load it: Rexume's messages then arrive [as they do without the plugin](usage.md#claude-code-messages), under Claude Code's own rules for messages. `rexume task cancel` and `rexume task answer` need a newer one than 2.1.331; 2.1.345 works.

## Install the program

### macOS

```sh
brew install entwining/tap/rexume
```

### Linux

Download the `.tar.gz` for your architecture (`uname -m`) and its `.sha256` file from the [latest release](https://github.com/Entwining/rexume/releases/latest) into an empty directory.

<details>
<summary>Verify build provenance (optional)</summary>

To also verify which workflow built the archive, run this before installing if you’re signed in to the [GitHub CLI](https://cli.github.com).

```sh
gh attestation verify rexume-*.tar.gz --repo Entwining/rexume --signer-workflow Entwining/rexume/.github/workflows/publish.yml
```

</details>

Check the download and install Rexume in `~/.local/bin`. Make sure that directory is on your `PATH`.

```sh
sha256sum -c rexume-*.tar.gz.sha256 &&
  tar -xzf rexume-*.tar.gz &&
  install -D -m 755 rexume-*/bin/rexume ~/.local/bin/rexume
```

### From source

You need Rust at or above the `rust-version` in `Cargo.toml`. Bundled SQLite needs a C compiler, provided by the Xcode Command Line Tools on macOS.

```sh
cargo install --locked --git https://github.com/Entwining/rexume --root ~/.local
```

This installs `~/.local/bin/rexume`. Put that directory on `PATH`, because the hooks run `rexume` by name. From a checkout, use `--path .` instead of `--git`.

## Install the hooks and the daemon

Installing the program does not install its hooks or background job. The Claude Code plugin [submits Rexume-tagged messages as your prompts](usage.md#claude-code-messages), including tags another session can forge, and [lets a worker's orchestrator answer its permission requests](usage.md#claude-code-permission-requests). To install:

```sh
rexume install
```

`install` writes the runtimes' hooks and your platform's job. It prints what it did as JSON.

| What | Where |
| --- | --- |
| Claude Code `SessionStart`, `UserPromptSubmit`, `Stop`, and `StopFailure` hooks | `~/.claude/settings.json` |
| Claude Code plugin `rexume`, registered through the `claude` on your `PATH` | `~/.local/share/rexume/claude-plugin` |
| Codex `SessionStart` hook | `~/.codex/hooks.json` |
| Pi extension | `~/.pi/agent/extensions/rexume.ts` |
| omp extension | `~/.omp/agent/extensions/rexume.ts` |
| Antigravity CLI plugin with hooks and the `rexume:rexume` skill | `~/.gemini/config/plugins/rexume/` |
| OpenCode plugin | `~/.config/opencode/plugins/rexume/tui.ts` |
| Rexume skill stub, which has the agent read the guide `rexume skill show` prints | `~/.claude/skills/rexume/SKILL.md` for Claude Code, `~/.agents/skills/rexume/SKILL.md` for Codex, Pi, and OpenCode |
| On macOS, LaunchAgent `io.github.entwining.rexume`, which runs `rexume daemon` | `~/Library/LaunchAgents/io.github.entwining.rexume.plist` |
| On Linux, systemd user service `rexume.service`, which runs `rexume daemon` | `$XDG_CONFIG_HOME/systemd/user/rexume.service`, or `~/.config/systemd/user/rexume.service` when the variable is unset or not absolute |

A runtime whose directory does not exist is skipped. The JSON says so. Antigravity CLI needs `~/.gemini/antigravity-cli`, Pi needs `~/.pi/agent`, omp needs `~/.omp/agent`, and OpenCode needs `~/.config/opencode`; install creates none of them.

The skill goes to `~/.claude/skills` when `~/.claude` exists. It goes to `~/.agents/skills` when `~/.codex`, `~/.pi/agent`, or `~/.config/opencode` exists. A `rexume` skill you wrote yourself there stays as it is.

### Moved configuration directories

The paths above are each runtime's default. Install uses the directory a runtime's own variable names instead, when that variable is set in the environment you run `install` in:

| Variable | Replaces | Holds |
| --- | --- | --- |
| `CLAUDE_CONFIG_DIR` | `~/.claude` | `settings.json` with the Claude Code hooks, and `skills/rexume` |
| `CODEX_HOME` | `~/.codex` | `hooks.json` with the Codex hook |
| `PI_CODING_AGENT_DIR` | `~/.pi/agent` | `extensions/rexume.ts` |
| `OPENCODE_CONFIG_DIR`, or else `XDG_CONFIG_HOME` with `opencode` in it | `~/.config/opencode` | `plugins/rexume/tui.ts` |

Install runs `claude plugin` with the same `CLAUDE_CONFIG_DIR`, and writes every one of these variables that is set into the job, so the daemon resolves the same directories and refreshes the files there. `uninstall` and `status` read the variables too. If you change one, run `rexume uninstall` with its old value and `rexume install` with the new one. `~/.agents/skills` has no variable.

An empty variable leaves the default. A value must be an absolute path; for `PI_CODING_AGENT_DIR` it may also be `~` or start with `~/`, which Pi reads as your home. Any other value, such as a relative path, names a directory that depends on where the runtime starts, so install skips that runtime and says why, rather than writing to the default, which the runtime would not read. The daemon and `status` leave it alone too.

omp's default profile also loads extensions from the directory `PI_CODING_AGENT_DIR` names. While that variable is set and omp is installed (`~/.omp` exists or `omp` is on your `PATH`), install writes no Pi extension, since omp would load it and report its sessions as Pi's; the JSON says so. `uninstall` still removes an extension an earlier install wrote there. An omp profile's agent directory gets no extension, and neither does an omp directory that `PI_CODING_AGENT_DIR` or `PI_CONFIG_DIR` moves: omp sessions there report nothing and take no notices.

If you install Claude Code, Codex, Pi, omp, OpenCode, or Antigravity CLI later, run `rexume install` again once it is set up. Running it again leaves one copy of each entry and keeps your other hooks and settings. Install [recognizes its entries by their commands, names, and markers](cli.md#how-install-recognizes-its-entries).

Codex runs a new hook only after you approve it. Open `/hooks` in Codex and trust the `rexume report codex` entry.

Codex also has to run without its shared app-server, which Codex uses by default and which runs every session's hooks outside the session's pane ([openai/codex#48500](https://github.com/openai/codex/issues/48500)). Rexume cannot tell which pane such a conversation is in, so it does not reopen it or collect its task results. Set `daemon_auto_start = false` under `[features]` in `~/.codex/config.toml`, then stop a server that already runs with `codex app-server daemon stop`, since Codex goes on using one it finds. For a single launch, pass `--no-daemon` instead. This was observed on Codex 0.179.0.

## Server and terminal settings

`install` records the first `rex` on `PATH` in the job. It uses the server in `REX_SERVER`, or else the default server: the Rex app's on macOS, `$XDG_RUNTIME_DIR/rex/server.sock` on Linux. Pass `--rex` or `--server` to choose others. The daemon keeps the `PATH` you ran `install` with. That is how it finds `codex` to send notices.

Rex's Program Resume starts an agent in restored panes itself when the agent reports its session to Rex and one of Rex's rules trusts the command, which leaves Rexume nothing to reopen there. Rexume [keeps following such a conversation](usage.md#rexs-program-resume), but for Claude Code Rex's resume brings back less than Rexume's. To leave an agent's conversations to Rexume, remove Rex's rule for it in [Rex's configuration file](https://www.superlogical.com/rex/docs/customize/resume-rules), under the name `rex config check` lists it by:

```lua
rex.set("resume.trust.claude", false)
```

`rex.set("resume.defaults", false)` turns off all of Rex's built-in rules instead. `rex config check` lists the rules in force, and `rex config reload` applies a change to running terminals.

On Linux, systemd runs your user services only while you are logged in. If your Rex server keeps running after you log out, run `loginctl enable-linger` once so that the daemon does too.

## Check the installation

`launchctl print gui/$(id -u)/io.github.entwining.rexume` on macOS shows whether the daemon runs. On Linux, use `systemctl --user status rexume`.

The daemon's log shows each restore and why each pane reopened its conversation or kept its shell. On macOS, it is `~/Library/Logs/rexume.log`. On Linux, read the journal with `journalctl --user -u rexume`.

If a configuration manager writes `~/.claude/settings.json`, declare all four Rexume hooks for Claude Code in its source. The daemon adds missing turn hooks only when it starts. `rexume status` lists them in `claude_hooks_missing` until then.

Agents started before `install` are recorded from their next session start. Seeing a restore happen means stopping the Rex server. That ends every terminal it runs, so it is not part of checking an install.

## Upgrade

Upgrade the program with `brew upgrade` or by installing over it. The daemon notices that its executable was replaced, and its job starts the new one. The new daemon also rewrites the job's plist or unit when this version writes it differently, keeping the `--rex`, `--server`, `PATH`, and directory variables install wrote there. The running job keeps the definition it was loaded from: launchd loads the new plist at your next login, and systemd starts the service from the new unit the next time it starts, as after the next upgrade. Run `rexume install` to apply it at once. A daemon that runs a command other than the job's, such as a development build, leaves the job as it is.

The new daemon replaces the Pi and omp extensions and the OpenCode plugin `install` wrote when their content differs. It never creates a missing one, so a removed one stays removed. It adds any Claude Code turn hooks the new version needs beside the `SessionStart` hook `install` wrote. Without that `SessionStart` hook, it creates no Claude Code hook. Removing it with a turn hook therefore keeps the turn hook removed too.

The daemon rewrites skill stubs `install` wrote but never creates one. It also rewrites the Claude Code plugin's files but never creates their directory. An installation from before the plugin gets it only when you run `rexume install` again. A running Claude Code session picks up a new plugin when it starts again or on `/reload-plugins`.

A running Pi, omp, OpenCode, or Antigravity CLI keeps the extension or plugin it loaded until it starts again or, in Pi, until you run `/reload`. `rexume task answer` and `rexume task cancel` can print `unsupported` for a worker until then. For Claude Code, only starting the session again changes that.

Run `rexume install` again to add support for runtimes introduced since your last install, including the `agy` plugin.

## Uninstall

```sh
rexume uninstall
```

This removes Rexume's hooks and any hook group left empty. It removes the Claude Code plugin through the `claude` on your `PATH`. It removes the Pi and omp extensions, the OpenCode and Antigravity CLI plugins, and skill stubs if `install` wrote them. It also removes the LaunchAgent or systemd service, which stops the daemon.

It keeps `~/.local/state/rexume`. That directory holds recorded panes, conversations, and task results. Delete it to remove them too. Then remove the program with `brew uninstall rexume`, or delete `~/.local/bin/rexume`.

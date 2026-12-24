# Set up Rexume

Install Rexume on the machine that runs the Rex server:

1. Check the [requirements](#requirements).
2. [Install the program](#install-the-program).
3. Run [`rexume install`](#install-the-hooks-and-the-daemon), which adds the hooks and the background job.
4. If you use Codex, [change two of its settings](#codex).

## Requirements

| What | Version |
| --- | --- |
| macOS | 15 or later, with the Rex app. Developed on Apple Silicon. |
| Linux | 5.3 or later on x86_64 or arm64, with systemd |
| Rex Server & CLI | [1.0.2-preview.1](https://www.superlogical.com/rex/changelog#server-1.0.2-preview.1) or later, with `rex` on `PATH` |
| Claude Code | 2.1.326 or later for Rexume's plugin. Answering a worker's permission request or cancelling its turn needs a version later than 2.1.331; 2.1.345 works. |
| OpenCode | 2.3 or later |
| Antigravity CLI | 1.6.2 is the earliest tested. Start it once before you install the hooks, and keep `agy` on `PATH`. |

Upgrade Rex before Rexume. `rex server status` shows the running server's version, which can differ from the app's, and `rex version` shows the CLI's. Rexume can reopen conversations on Rex servers from 0.1.0-preview.23, and records none on older ones, but the guide your agents read needs the version in the table.

If your old Rex server had no session restore, the first restart after the upgrade brings nothing back, because that server saved nothing.

## Install the program

### macOS

```sh
brew install entwining/tap/rexume
```

### Linux

Download the `.tar.gz` for your architecture (`uname -m`) and its `.sha256` file from the [latest release](https://github.com/Entwining/rexume/releases/latest) into an empty directory.

<details>
<summary>Verify build provenance (optional)</summary>
<br>

To verify which workflow built the archive, run this in the same directory. It needs the [GitHub CLI](https://cli.github.com), signed in.

```sh
gh attestation verify rexume-*.tar.gz --repo Entwining/rexume --signer-workflow Entwining/rexume/.github/workflows/publish.yml
```

</details>

Check the download and install Rexume in `~/.local/bin`:

```sh
sha256sum -c rexume-*.tar.gz.sha256 &&
  tar -xzf rexume-*.tar.gz &&
  install -D -m 755 rexume-*/bin/rexume ~/.local/bin/rexume
```

Make sure `~/.local/bin` is on your `PATH`, because the hooks run `rexume` by name.

### From source

You need Rust at or above the `rust-version` in `Cargo.toml`, and a C compiler for the bundled SQLite. On macOS, the Xcode Command Line Tools provide one.

```sh
cargo install --locked --git https://github.com/Entwining/rexume --root ~/.local
```

This installs `~/.local/bin/rexume`. Put that directory on your `PATH`. From a checkout, use `--path .` instead of `--git`.

## Install the hooks and the daemon

```sh
rexume install
```

This connects Rexume to each agent you have set up and starts its background job, the daemon. It prints what it did as JSON, including the agents it skipped and why.

The Claude Code plugin [submits Rexume's messages as your prompts](usage.md#claude-code-messages), and another session can fake such a message. It also [lets the agent that started a worker answer the worker's permission requests](usage.md#claude-code-permission-requests).

Run `rexume install` again after you set up another agent, to use it at once: Claude Code and Codex need it, and the daemon sets up Pi, omp, OpenCode, or Antigravity CLI only when it next starts, as after an upgrade or a login. Install keeps one copy of each entry and leaves your other hooks and settings alone.

### Codex

Codex needs two changes before Rexume can follow it:

1. Open `/hooks` in Codex and trust the `rexume report codex` entry. Codex runs a new hook only after you approve it.
2. Turn off the shared app-server. Set `daemon_auto_start = false` under `[features]` in `~/.codex/config.toml`, then run `codex app-server daemon stop` to stop one that is already running.

Codex uses the shared app-server by default and runs every conversation's hooks from it, so Rexume [cannot tell which pane a conversation is in](https://github.com/openai/codex/issues/48500) (observed on Codex 0.179.0). It then neither reopens that conversation nor collects its results. To skip the shared app-server for one launch only, run `codex --no-daemon`. The hook still needs your trust.

### What gets installed

| What | Where |
| --- | --- |
| Claude Code `SessionStart`, `UserPromptSubmit`, `Stop`, and `StopFailure` hooks | `~/.claude/settings.json` |
| Claude Code plugin `rexume`, registered through the `claude` on your `PATH` | `~/.local/share/rexume/claude-plugin` |
| Codex `SessionStart` hook | `~/.codex/hooks.json` |
| Pi extension | `~/.pi/agent/extensions/rexume.ts` |
| omp extension | `~/.omp/agent/extensions/rexume.ts` |
| Antigravity CLI plugin with hooks and the `rexume:rexume` skill | `~/.gemini/config/plugins/rexume/` |
| OpenCode plugin | `~/.config/opencode/plugins/rexume/tui.ts` |
| Rexume skill, a stub that has the agent read the guide `rexume skill show` prints | `~/.claude/skills/rexume/SKILL.md` for Claude Code, `~/.agents/skills/rexume/SKILL.md` for Codex, Pi, and OpenCode |
| The record of which agents Rexume set up and which you removed | `~/.local/state/rexume/integrations.json` |
| On macOS, LaunchAgent `io.github.entwining.rexume`, which runs `rexume daemon` | `~/Library/LaunchAgents/io.github.entwining.rexume.plist` |
| On Linux, systemd user service `rexume.service`, which runs `rexume daemon` | `$XDG_CONFIG_HOME/systemd/user/rexume.service`, or `~/.config/systemd/user/rexume.service` when the variable is unset or not absolute |

Install skips an agent whose configuration directory does not exist, and creates none. It looks for `~/.gemini/antigravity-cli` for Antigravity CLI, and for `~/.claude`, `~/.codex`, `~/.pi/agent`, `~/.omp/agent`, and `~/.config/opencode` for the others. It leaves a `rexume` skill you wrote yourself as it is. The command reference explains [how it recognizes its own entries](cli.md#how-install-recognizes-its-entries).

### Moved configuration directories

If you moved an agent's configuration, run `rexume install` with that agent's own variable set:

| Variable | Replaces | Holds |
| --- | --- | --- |
| `CLAUDE_CONFIG_DIR` | `~/.claude` | `settings.json` with the Claude Code hooks, and `skills/rexume` |
| `CODEX_HOME` | `~/.codex` | `hooks.json` with the Codex hook |
| `PI_CODING_AGENT_DIR` | `~/.pi/agent` | `extensions/rexume.ts` |
| `OPENCODE_CONFIG_DIR`, or else `XDG_CONFIG_HOME` with `opencode` in it | `~/.config/opencode` | `plugins/rexume/tui.ts` |

Install saves these variables in the job, so the daemon uses the same directories. `rexume uninstall` and `rexume status` read them too. To change one, run `rexume uninstall` with its old value and `rexume install` with the new one.

Use an absolute path. `PI_CODING_AGENT_DIR` can also be `~` or start with `~/`. With any other value, install skips that agent and says why. An empty variable means the default.

omp supports only its default directory, `~/.omp/agent`. Sessions in an omp profile, or in a directory `PI_CODING_AGENT_DIR` or `PI_CONFIG_DIR` moves, are not recorded. While `PI_CODING_AGENT_DIR` is set and either `~/.omp` exists or `omp` is on your `PATH`, install also skips Pi, because omp would load Pi's extension and report its own sessions as Pi's.

## Server and terminal settings

**Let Rexume reopen Claude Code.** Rex's Program Resume restarts Claude Code itself, but [with less than Rexume brings back](usage.md#rexs-program-resume). To leave Claude Code to Rexume, remove Rex's rule in [Rex's configuration file](https://www.superlogical.com/rex/docs/customize/resume-rules):

```lua
rex.set("resume.trust.claude", false)
```

Run `rex config reload` to apply it to running terminals. `rex config check` lists the rules by name, so you can turn off another agent's the same way. `rex.set("resume.defaults", false)` turns off all the built-in ones.

**Keep the daemon running on a Linux server.** systemd runs your user services only while you are logged in. If your Rex server keeps running after you log out, run `loginctl enable-linger` once.

**Use another server or `rex`.** The daemon uses the first `rex` on `PATH` and the server in `REX_SERVER`, or else the default one: the Rex app's on macOS, `$XDG_RUNTIME_DIR/rex/server.sock` on Linux. Pass `--rex` or `--server` to `rexume install` to choose others. The daemon keeps the `PATH` you installed with and finds `codex` and `agy` through it, so install again if either moves.

## Check the installation

See whether the daemon runs:

```sh
launchctl print gui/$(id -u)/io.github.entwining.rexume  # macOS
systemctl --user status rexume                           # Linux
```

Agents that were already running are recorded from their next session start, so restart them. You don't need to test a restore: that means stopping the Rex server, which ends every terminal it runs.

The daemon's log says why each pane reopened its conversation or kept its shell. On macOS, it is `~/Library/Logs/rexume.log`. On Linux, run `journalctl --user -u rexume`.

If a configuration manager writes `~/.claude/settings.json`, declare all four Claude Code hooks in its source. While Rexume's `SessionStart` hook is there, `rexume status` lists the others that are missing in `claude_hooks_missing`, and the daemon adds them when it next starts. Without `SessionStart`, it lists and adds nothing.

## Upgrade

Run `brew upgrade rexume`, or install the new version over the old one. The daemon notices and restarts itself, then updates the Pi and omp extensions, the OpenCode and Antigravity CLI plugins, and the skill files to the new version's. It also sets up, once, an agent you began to use or Rexume began to support since your last install. A file of these that you deleted stays deleted until you run `rexume install`. It updates the Claude Code plugin, and adds any Claude Code hooks the new version needs unless you removed Rexume's `SessionStart` hook.

After an upgrade:

- Restart running agents so that they load the new plugin or extension. In Pi, `/reload` is enough. Until then, `rexume task answer` and `rexume task cancel` can print `unsupported` for them.
- Run `rexume install` again after you set up Claude Code or Codex for the first time, whose hooks live in your own settings, or to apply a changed job definition at once instead of at your next login or service start.

## Uninstall

```sh
rexume uninstall
```

This removes everything `install` added and stops the daemon. It needs `claude` on your `PATH` to remove the Claude Code plugin.

To keep Rexume out of one agent and leave the rest working, name it:

```sh
rexume uninstall --agent pi
```

The names are `claude`, `codex`, `pi`, `omp`, `opencode`, and `agy`. The daemon keeps running, and neither an upgrade nor a later `rexume install` sets that agent up again until you run `rexume install --agent pi`. Rexume then no longer reopens that agent's conversations after a restart, follows it as an interactive worker, or sends it notices. Codex, Pi, and OpenCode read the same skill directory, `~/.agents/skills`, so the Rexume skill stays listed in a removed one of them while another is set up.

It keeps `~/.local/state/rexume`, which holds recorded panes, conversations, and task results. Delete that directory to remove them too. Then remove the program with `brew uninstall rexume`, or delete `~/.local/bin/rexume`.

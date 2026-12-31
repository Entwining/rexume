# Use Rexume

- [Hand work to other agents](#hand-work-to-other-agents)
- [After a restart](#after-a-restart)
- [Known limits](#known-limits)

## Hand work to other agents

Ask your agent in your own words, and name the agent or model you want if you care which one does the work:

> Have Codex review this change while you write the release notes.

Your agent starts each worker in its own Rex pane, gives it the task, and gets a notice when the worker finishes. It then reads the answer, follows up if needed, and reports to you. If a worker stops on a question, your agent answers it or asks you in the conversation you started. A Codex worker can also ask while it keeps working, which your agent may miss.

**When a worker stops,** Claude Code and Pi can hear about a block or failure after the current tool calls finish. Other agents, including Codex in persistent mode, get notices between turns. A question can change or disappear in that time. Your agent checks what the worker needs now and can use `rexume task wait` during a turn to hear sooner.

**Watch or take over.** Workers run in the background unless you ask to see them. Ask your agent to show a worker, and it opens the worker's pane in a tab. You can type there like in any other pane.

**When a worker replies,** “I started the tests” still leaves your agent responsible for collecting the result. Once your agent releases a worker, Rexume closes the pane only if it can verify that nobody has taken it over. Ask your agent to keep the pane before typing there.

**When the subject changes,** a [work scope](cli.md#work-scopes) keeps track of who owns each assignment and what still needs evidence. Your agent can offer the scope to a fresh conversation in a visible tab. Control changes hands only when that conversation accepts, even if the first agent disappears.

**When a worker runs out of quota,** your agent asks you what to do as soon as it learns of the stop, with the choices and the reset time if known. Say beforehand what it may do, such as “if Opus runs out, use Sonnet,” and it does that without asking.

**To run a worker elsewhere,** try “Run agy on my laptop and bring the review back here.” As a [remote worker](cli.md#remote-workers), agy uses the laptop's account and files. Its pane belongs to the session you are in; the laptop lists a session with the same name and “(remote)” while the pane is open, because Rex runs the program there. The laptop needs the same Rexume version and the commit you want reviewed. Edits on your desktop stay there.

**Before closing a session,** check which panes belong to it. Quitting the Rex app leaves them running. Closing the Rex session from either device closes all its panes, even hidden ones and the one running agy on your laptop. If the review must continue independently, start it in a separate session and check that it has everything it needs.

**If a worker hangs,** no notice comes, because a command that never returns [looks the same as long work](design.md#limits). Ask your agent to check on it.

### Answer or cancel a worker

Your agent is told when a worker waits for a permission. For some workers it can answer the request, or stop the running turn, without touching the pane:

| Worker | Answer a permission request | Cancel a turn |
| --- | --- | --- |
| Claude Code | [Allow once or deny](#claude-code-permission-requests) | Yes |
| omp, OpenCode, `rexume acp` | Any option offered | Yes |
| Pi | No | Yes |
| Codex, Antigravity CLI | [No](design.md#limits) | [No](design.md#limits) |

You can always answer in the worker's pane yourself. The first answer counts. Use the pane where the table says no, when Claude Code is [too old](setup.md#requirements), and for the few requests that can only be answered there.

### Other agents

`rexume acp` runs an agent Rexume has no integration for, if it speaks the [Agent Client Protocol](https://agentclientprotocol.com). Sign in with the agent's own program first, then start it in a pane:

```sh
rexume acp 'Review the parser' -- qwen --acp
```

Your agent can also start it as a worker. Results, follow-ups, and notices work as they do for other agents. The pane shows a plain transcript with a line to [type prompts on](cli.md#acp).

Rexume saves the agent's command line, so pass a secret through the environment or a wrapper script, not as an argument.

### Run the commands yourself

Your agent runs these commands for you. To run them by hand, or to write your own tooling, use the pane of the conversation that should own the work:

```sh
rexume task start --key parser-1 --title 'review the parser' --interactive -- claude 'Review the parser'
```

This prints the task's `id`. Put `--tab Review` before `--interactive` to see the worker in a tab, and give each new task its own `--key`.

| Command | Use it to |
| --- | --- |
| `rexume task wait ID` | wait for the result |
| `rexume task list [ID]` | check one worker or all your workers for questions and results you still need to acknowledge |
| `rexume task show ID` | read the result, or what the worker is waiting for |
| `rexume task send ID --message TEXT` | send a follow-up, which waits its turn if the worker is busy |
| `rexume task next ID` | collect a turn the worker finished on its own, such as a report after CI |
| `rexume task answer ID REQUEST OPTION` | answer a permission request |
| `rexume task cancel ID` | stop the running turn |
| `rexume task abandon ID` | stop waiting, and leave the worker alone |
| `rexume task handoff ID --to BLOCK` | give the task to another conversation |
| `rexume task keep ID` | protect the terminal before taking it over |
| `rexume task release ID...` | finish with one or more workers after reading their results, so their unused panes can close |

For independent work, start each worker before waiting. Use `rexume task wait ID1 ID2 --any --results` to act on the first result or `--all --results` to collect both together. If both are done and neither needs a follow-up, `rexume task release ID1 ID2` acknowledges both without printing the results again.

If you lose a wait's output, look up the task in `rexume task list`. For each entry in `unacknowledged_rounds`, run `rexume task show ID --round N`. An earlier reply can still be there while the worker is busy with a follow-up.

The [command reference](cli.md#task) has the rest, such as registering a worker you started yourself and taking a result from a file.

`rexume export` prints every task and restore Rexume has recorded, including old tasks these commands no longer find, as [JSON Lines](cli.md#export).

## After a restart

Rex restores its sessions, tabs, and panes after its server stops, with a new shell in each pane. In the panes that ran Claude Code, Codex, Pi, omp, OpenCode, [Antigravity CLI](#antigravity-cli), or an agent under [`rexume acp`](#agents-under-rexume-acp), Rexume reopens the conversation.

| Before the server stopped | After it starts again |
| --- | --- |
| A turn was running | The conversation reopens, and Rexume asks it to continue that turn, once |
| The conversation was idle, waiting for you, or cancelled | It reopens without a new turn |
| You had quit the agent and were back in your shell | The pane shows a shell |
| The pane was opened just for the agent and stayed open after it exited | The conversation can reopen without a new turn |
| You had closed the pane | It stays closed |
| Another program was running | Rexume doesn't restart it |

A conversation never reopens in two panes. One that never got a first prompt may have nothing to reopen, and neither do runs that keep no record, such as `codex exec --ephemeral` or `pi -p`.

Some turns are handled differently:

- If Rexume didn't see the server stop while the turn ran, the conversation reopens and waits for you.
- A worker whose turn was recorded as cancelled when the server stopped, as Pi does, waits for the agent that owns it to decide.
- OpenCode needs no prompt to continue, since its own background service finishes the turn.

**After a shutdown or logout,** the system can end your agents before it stops Rex, which looks as if you had quit them. Pi, omp, OpenCode, and `rexume acp` record the difference if they have time to, and their conversations then reopen without a new turn. Claude Code, Codex, and Antigravity CLI don't, so their panes may show a shell.

To reopen a conversation, Rexume types a short `rexume gate` line at the pane's empty prompt, which runs your own alias or shell function for the agent. It waits up to 30 seconds for a prompt that looks empty, and otherwise leaves the pane to you. [Don't type in the pane](#panes) until then.

A restored pane starts with an empty screen, because Rex does not bring back earlier output yet.

### Conversation settings

| Agent | Comes back with | Doesn't keep |
| --- | --- | --- |
| Claude Code | The model and effort of its last answer, not counting turns that ran a skill; the last permission mode, bypass included; its provider; and [some launch flags](cli.md#report), such as `--remote-control` | Other launch flags |
| Codex | The last model and effort, its approval policy, and its permissions | |
| Pi | The last model and thinking level, and the [launch flags](cli.md#report) for its tools, extensions, and resources | Other launch flags |
| omp | The last model and thinking level | `--approval-mode` and `--yolo`: your settings decide |
| OpenCode | The session's agent, model, and permission rules | `--auto`: your TUI settings decide |
| Antigravity CLI | `--sandbox`, `--mode`, `--agent`, `--model`, and `--effort` as launched | Other launch flags, `--dangerously-skip-permissions` included |
| `rexume acp` | The agent's command line | Options changed while it ran |

Rexume doesn't reopen an Antigravity CLI conversation launched with `--settings`, which can hold private values.

### Rex's Program Resume

Rex can also restart some agents itself. [Rex's documentation](https://www.superlogical.com/rex/docs/features/session-restore#programs-that-resume) lists them. Rexume types nothing in a pane where Rex did so. It keeps following the conversation, and asks it once to continue a turn the restart cut off, unless it isn't ready within 30 seconds or has moved on.

For Claude Code, Rex brings back less than Rexume:

- The model, effort, and permission mode are the ones it was launched with, not ones you changed later. Without launch flags, the effort and a Manual or bypass permission mode are lost.
- A provider you chose through a launch variable is kept only if Rex's [resume rule](https://www.superlogical.com/rex/docs/customize/resume-rules) lists that variable in `kept_env`.

To have Rexume reopen Claude Code instead, [turn off Rex's rule](setup.md#server-and-terminal-settings).

Rexume sends no continuation prompt to Codex, Antigravity CLI, or omp in a pane where Rex restarted them. omp continues by itself. For the others, ask the conversation to go on.

### Check a restore

```sh
rexume status
```

This lists the restored panes that still need attention, each with a `note` that says why:

| State | What it means |
| --- | --- |
| `planned` | Rexume waits for the shell to finish reading its startup files and show a prompt with nothing typed. A prompt that does not end in a space keeps it waiting. |
| `typed`, `unknown` | The line is about to be written or may have reached the shell, but its gate has not claimed the restore. After 5 seconds without a claim it is `unknown`. Rexume does not type it again, because the line may still be running. |
| `opened` | The conversation already ran in this pane, as after Rex resumes it, so nothing was typed. It is listed only while the prompt that continues a cut-off turn is unconfirmed, and `continuation` says how far that got. |
| `skipped` | The pane closed, the conversation opened in another pane, or the shell was not ready for input at an empty prompt within 30 seconds. If the note names another pane, look there before you start the conversation again. |
| `failed` | The line could not be sent or the server refused it. |

For `opened`, `continuation` is `pending` while Rexume waits for the conversation, `sending` while it sends the prompt, `unknown` when the prompt may have arrived, and `skipped` when it wasn't sent. Look at the conversation before you ask it to go on.

`rexume status` also lists notices that may not have reached your agent. If `epoch_error` is set, the daemon hit an error while following the Rex server and records nothing until it connects again. The [daemon's log](setup.md#check-the-installation) shows the restores that worked.

If the agent's command failed when a pane reopened, fix the cause, open a new pane, and run the same `rexume gate` line there. It prints the command that reopens the conversation, or points to the pane where it already runs. That command doesn't continue a turn that was cut off, so ask the conversation to go on. If it was a worker, tell the agent that started it instead.

## Known limits

These are the ones you may run into. The [design](design.md#limits) lists every known one and why it exists.

### Panes

- Text you type in a restored pane before its conversation reopens can be cleared. In zsh and bash, Ctrl-Y brings it back. Some of it can also run with Rexume's line: what follows the cursor in a vi keymap, and in zsh the earlier lines of a command of several.
- A shell with line editing turned off, or whose startup files ask a question, never looks ready, so its conversation doesn't reopen.
- Rexume treats every closed pane as closed by you, even when an app or script closed it.
- A pane opened or closed within about a second before a crash can come back as it was before.
- A draft you typed into a finished worker's input box but didn't send is lost when Rexume closes the pane.
- A background worker your agent never released stays open and comes back after every restart. Find it by its `placement` in `rex block ls -s SESSION --json`, and close it with `rex block close BLOCK`.
- Your agent mutes a worker's tab so that it doesn't alert you. This needs Remote Control in the Rex app, and doesn't cover an app that attaches later.
- A worker started on another machine supports one round. An interactive remote pane stays open after release. Check it before closing it yourself.

### Claude Code messages

The Claude Code plugin submits a message that starts with a Rexume token as your own prompt, without checking that Rexume wrote it. Another session's model can fake one and skip the approval your rules for incoming messages would require. A session that can run commands could reach the conversation through `rexume task send` anyway. A fake message can neither cancel a turn nor answer a permission request.

If you set `crossSessionInbound` to `refuse`, Claude Code drops Rexume's messages before the plugin sees them.

Without the plugin, Rexume's messages arrive under [Claude Code's own rules](https://code.claude.com/docs/en/cross-session-messaging#control-inbound-messages). That is the case when you disabled the plugin, [Claude Code is too old for it](setup.md#requirements), the session started before you installed it, or you just stopped a turn and haven't typed since. What happens then depends on `crossSessionInbound`:

| Setting | Rexume's messages |
| --- | --- |
| Unset | Arrive if the session asks for permissions. If it bypasses them, each waits for your approval and is dropped after [`dialogExpiry`](https://code.claude.com/docs/en/settings-reference#dialogexpiry), five minutes by default. |
| `accept` | Arrive, as do other sessions' messages |
| `hold` | Wait until an `accept` applies |

Rexume never sends a dropped message again. If it was a request to a worker, its round stays open until your agent abandons it or the worker's pane closes.

### Claude Code permission requests

The agent that owns a worker can allow its request once or deny it. When auto mode's safety check flagged the call, the request's title says so and gives the reason. A subagent's request, a question, and a plan's approval can be answered only in the pane.

The plugin keeps one small `rexume` process running while a permission dialog is open.

### Claude Code turns

- When you interrupt a worker's turn, or one of your hooks rejects its prompt, Rexume isn't told. The round stays open until the worker takes other input, a `rexume task cancel` goes through, or your agent stops waiting with `rexume task abandon`.
- When auto mode's safety check keeps giving no verdict, Claude Code stops the turn. The round ends as `failed`, or as `cancelled` if the next prompt was recorded first.
- A `Stop` hook that makes Claude Code go on after its answer leaves the conversation `working`, so a restart then continues it. The same happens if the server stops just after an answer.
- The plugin keeps one small `rexume` process running in every interactive conversation in a Rex pane, so that its turn can be cancelled.

### Claude Code providers and launchers

A provider variable your shell exports, such as `AWS_PROFILE`, looks like one you set for a single launch. The conversation reopens with the value it started with, even if you changed your shell profile since. Start the conversation again yourself to pick up the new value.

If you start Claude Code through a launcher that picks a provider or account, have it [declare its command](cli.md#a-launchers-command). Otherwise the conversation reopens with the launcher's default choice.

### Codex messages and skills

- Answer requests and collect results in the conversation that started the worker. A saved `/side` chat has its own workers. Opening one in a worker's pane keeps that pane open after release.
- After a restart, Rexume reopens the main conversation. To pick up a side chat's workers, run `codex resume ID` with that chat's ID.
- If you see `no current report for this Codex thread in this pane` after switching back from `/fork` or upgrading with a side chat open, exit Codex and run `codex resume ID` for the affected thread. In the main conversation, you can instead run `/compact` and retry on the next turn.
- After you interrupt a turn, Codex holds queued messages until someone types in the conversation, Rexume's included (observed on Codex 0.164.0). [openai/codex#56914](https://github.com/openai/codex/issues/56914) asks Codex to show when it does.
- Codex doesn't load a skill whose `SKILL.md` is a symbolic link, such as one into a dotfiles repository (observed on Codex 0.167.1).

### Antigravity CLI

- Open `/config` to set **Rendering Mode** to full screen or lower **Verbosity** to show fewer tool details.
- Rexume follows the standalone `agy` TUI, not a shared server (`agy --server`).
- After you open, fork, or switch a conversation by hand, start a turn. Until then, Rexume may reopen the previous one.
- To let your agent answer permissions and cancel turns, start the worker as `rexume acp 'Review the diff' -- agy acp`. Denying a permission there can end the round as `completed` with an empty answer.
- `rexume task send` and notices arrive as system messages, which the pane may not show. Check `rexume task show` before sending anything again.

### OpenCode turns

- OpenCode's background service runs the turns. Closing a worker's pane ends its round as `worker_closed`, but the turn goes on.
- A subagent goes on after its parent's turn ends, and can then wait for a permission. `rexume task show` prints that request, and your agent can answer it.
- A task belongs to the OpenCode session that registered it. Its notices wait until a pane shows that session again. Rexume refuses task commands from a session it hasn't recorded, such as a subagent's.
- A pane reopens the session it showed last, even if you had gone back to the home screen with `/clear` or `/new`.

### Agents under `rexume acp`

- When the agent asks for a permission, press Tab and then the key next to an option. Ctrl-C on an empty line cancels the turn, and pressed again closes the agent. The [command reference](cli.md#acp) lists the keys.
- The conversation reopens after a restart only if the agent supports the protocol's `session/load` or `session/resume`. Otherwise the pane shows a shell.
- If the agent can no longer open the session, the pane shows its error and returns to the shell, and a worker's round ends as `failed`.

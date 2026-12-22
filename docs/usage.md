# Restores and worker results

## Restoring conversations

Rex restores its own sessions after its server stops. Tabs, panes, and labels come back under the same IDs. Each pane starts a new login shell. Rexume needs [a Rex version that saves sessions](setup.md) to reopen their conversations.

In each restored pane that ran Claude Code, Codex, Pi, omp, OpenCode, [Antigravity CLI](#antigravity-cli), or an agent under [`rexume acp`](#agents-under-rexume-acp), Rexume waits for the shell to be ready with nothing typed at its prompt.

An interrupted conversation that Rexume reopens continues once. Its last status must have been working, and its own record must show a turn that had not ended, or one the server's end itself cancelled: the server's end hangs up the terminal, and Pi records the turn it was running as cancelled before it exits. A worker's turn cancelled that way does not continue: its task shows the turn as cancelled, and the task's owner decides what follows. Rexume reopens it with one prompt to continue. OpenCode runs its turns in a background service of its own, which goes on with a cut-off turn by itself, so an OpenCode conversation reopens without that prompt.

A conversation otherwise reopens without a new turn when it was still the pane's program. It also reopens when the pane was created to run it and it had exited. A conversation a shutdown, a logout, or another signal ended also reopens, as long as Rex saw no other program in its pane afterwards: the system ends the pane's programs before the Rex server stops. That needs Rex to have seen the conversation's program leave the pane, and no pane to have run the conversation since. Pi, omp, OpenCode, and `rexume acp` record such an end; Claude Code, Codex, and Antigravity CLI do not, so their panes keep the shell. Finished, cancelled, or waiting conversations get no new turn, and neither does one a signal ended before the server stopped. Panes you closed stay closed. The same conversation never reopens in two panes.

The shell stays in every other pane. That includes a pane whose conversation you quit, or whose conversation another pane reopens. It includes a Claude Code, Codex, omp, or Antigravity CLI conversation that had no session record yet. Runs with no record to reopen also leave the shell, such as an ephemeral `codex exec`, `pi -p`, or `omp -p`. Other programs are not restarted.

Rexume types a short `rexume gate` line into the shell to reopen a conversation. The command runs through your alias or shell function for the agent's command, as it would when you start it yourself. The line starts with a space. A shell history that ignores such lines keeps it out.

The line starts the conversation once. When the agent's command fails there, as when it no longer finds the program it named, fix the cause and run the line again: it prints the command that reopens the conversation. Run it in a shell started after the fix, such as in a new pane. The command leaves out the prompt that would have continued a cut-off turn, so ask the conversation to go on if you want it to, or for a task's worker, tell its owner. When the conversation has reported from another pane since the restore was planned, the line prints no command and points there instead. `rexume status` does not list such a restore, because its gate claimed it.

Rexume types nothing into a pane where it sees that you started typing or another program runs. It stops waiting after 30 seconds and leaves the pane to you. The [shell input checks have limits](#shell-input), including a race with your typing.

Rex does not bring back a pane's earlier output yet. A restored pane starts with an empty screen.

### Conversation settings

For Antigravity CLI, Rexume passes the conversation ID and `--no-server`, plus `-i PROMPT` for a continuation. It keeps the launch values of `--sandbox`, `--mode`, `--agent`, `--model` and `--effort`. It drops other flags, including `--dangerously-skip-permissions`. It skips sessions launched with `--settings`, which can contain private values and permission rules. Other conversations Rexume reopens come back with the model and effort they last used. Claude Code also keeps its supported [launch flags](cli.md#report), such as `--remote-control`, and Pi the [launch flags](cli.md#report) that set its tools, extensions, and resources, such as `--tools`. Claude Code keeps the variables that chose its provider, or the command of a launcher that [declares its provider or account choice](cli.md#a-launchers-command).

A Claude Code conversation Rexume reopens comes back in the permission mode its record last shows, including bypass mode. Claude Code's own resume does not bring that mode back. Codex restores its approval policy and permissions itself. Pi has no permission modes. OpenCode keeps a session's agent, model, and permission rules in the session.

omp takes its approval mode from launch flags and settings rather than its session. A conversation started with `--approval-mode` or `--yolo` therefore reopens in the mode its settings give. OpenCode likewise takes `--auto` from its command line, so a conversation started with it reopens in the permission mode its TUI settings give, which asks by default.

### Rex's Program Resume

Rex servers with Program Resume can start a pane's program again themselves, when the program reported how to resume it and one of Rex's rules trusts that command. [Rex's documentation](https://www.superlogical.com/rex/docs/features/session-restore#programs-that-resume) lists the agents that report and the rules Rex ships. Rexume reopens every conversation Rex does not resume as before.

Rexume types nothing into a pane where Rex resumed the conversation. It keeps following the conversation there, so tasks go on, and the restore ends `opened`. When the server's end cut off a turn there, Rexume sends the continuation prompt the way it sends that conversation its notices, once the conversation is the pane's foreground program and neither runs a turn nor waits for the user. It sends it at most once, and not at all when the conversation's record shows a prompt or a turn's end since the restart, or when 30 seconds pass first. Codex and Antigravity CLI get none because they report a resumed conversation only when someone starts its next turn. Nor does an omp conversation: the command omp reports to Rex is `omp --restore`, which goes on with the interrupted turn itself. An OpenCode conversation needs none either, since its turn goes on by itself.

Rex's resume of Claude Code brings back less than Rexume's:

- The conversation starts with the flags it was launched with, so a model, effort, or permission mode changed later comes back as it was at launch. Without such flags, Claude Code's own resume keeps neither the effort nor a Manual or bypass permission mode.
- If you chose a provider through a launch variable, Rex keeps its value only if the matching [resume rule](https://www.superlogical.com/rex/docs/customize/resume-rules) lists it in `kept_env` (`rex config check --json`). Otherwise the resumed conversation uses the new terminal's environment.

To have Rexume reopen an agent's conversations, [turn off Rex's rule](setup.md#server-and-terminal-settings) for it.

## Check a restore

```sh
rexume status
```

This lists restored panes where Rexume set out to reopen a conversation and no gate has claimed the restore, and those where Rex resumed it and the continuation prompt for a turn the server's end cut off has not been sent. Successful restores appear in the [daemon's log](setup.md#check-the-installation).

It also lists notices whose delivery is unconfirmed and that are still needed. These include notices sent or that failed to send. A finished round needs its notice until the orchestrator acknowledges it. A blocked episode needs its notice until the episode ends. Unread turns need their notice until a round starts or the task is released.

When the daemon's latest observation of the server ended with an error, `epoch_error` gives it. The daemon records nothing until it connects again without an error.

A pane's `note` says why it is in its state:

| State | What it means |
| --- | --- |
| `planned` | Rexume waits for the shell to finish reading its startup files and show a prompt with nothing typed. A prompt that does not end in a space keeps it waiting. |
| `typed`, `unknown` | The line is about to be written or may have reached the shell, but its gate has not claimed the restore. After 5 seconds without a claim it is `unknown`. Rexume does not type it again, because the line may still be running. |
| `opened` | The conversation already ran in this pane, as after Rex resumes it, so nothing was typed. Listed only while the continuation prompt for a turn the server's end cut off has not been sent: `continuation` is `pending` while Rexume waits for the conversation to take it, `unknown` when it may have arrived, and `skipped` when it was not sent; then ask the conversation to go on if you want it to. |
| `skipped` | The pane closed, the conversation opened in another pane, or the shell was not ready for input at an empty prompt within 30 seconds. A conversation the note says was opened in another pane had reported from there when the restore checked, so look there before starting it again; otherwise start it yourself if you want it there. |
| `failed` | The line could not be sent or the server refused it. |

The daemon [records each restore step before its side effect](design.md#restore).

## Hand work to a worker

An agent with Rexume's skill reads the guide `rexume skill show` prints. The guide also covers starting agents in Rex panes and reading their answers.

The skill starts a worker nobody needs to watch in a detached pane of the orchestrator's session. A worker you want to watch or take over gets a separate tab in that session. Participants in a round can share a tab. The orchestrator handles implementation questions and asks you in your original conversation when it needs your decision. If you need to interact with the worker directly, the orchestrator moves its running pane into the worker tab. When it no longer needs a registered worker, the orchestrator releases the task. It reports any detached worker it leaves running.

With Rex's Let agents name sessions setting on, Rex's session-start hook tells an agent that runs it to name the session that holds its pane, workers included; `rex skill status` lists the agents that run the hook, such as Claude Code and Codex. The skill begins the task of each worker agent it starts in the orchestrator's session by saying that the orchestrator owns the session name. That is an instruction the worker reads, not a restriction Rexume enforces, so a worker can still rename the session.

Run task commands from the orchestrator's own Rex pane. They find the orchestrator through `REX_BLOCK`. Start a worker from there. Rexume records its task before the program runs.

```sh
rexume task start --key parser-1 --title 'review the parser' --interactive -- claude 'Review the parser'
```

Use `--tab Review` to watch the worker, or omit it to keep the worker out of the tab list. For a pane you just started yourself, use `rexume task add --worker "$WORKER_BLOCK" --title 'review the parser'`. Either command's `id` is the `ID` the following commands take. For a manually started worker, [the first turn can finish before registration](cli.md#task).

### Other agents

`rexume acp` runs an agent Rexume has no integration for, if it speaks the [Agent Client Protocol](https://agentclientprotocol.com). Use it in a pane of your own or as a worker's command:

```sh
rexume task start --key parser-2 --title 'review the parser' --interactive -- rexume acp 'Review the parser' -- qwen --acp
```

The pane shows a plain transcript. You can [type prompts below it](cli.md#acp). Results, follow-ups, and notices work as they do for the other agents. Sign in with the agent's own program first.

Rexume saves the agent's command line. Pass a secret through the environment or a wrapper script, not as an argument.

### Read, acknowledge, and release

When a finished notice arrives, use the round number it names. A later round may already be open.

```sh
rexume task show ID --round N
rexume task ack ID --round N
```

Once you have handled every round and are done with the worker, `rexume task release ID` also acknowledges its rounds. The daemon can then close a disposable worker's pane, but only if nothing has happened in it since the result. After a restart, it closes a released worker's restored pane once the shell's line editor is active at an empty prompt. Otherwise it keeps the pane.

To wait in the orchestrator's own turn, run `rexume task wait ID`. Its JSON identifies the round it waited on and includes the result when its state is `completed`. Exit status 0 also covers a round that ended without a result. Exit status 3 means the worker was blocked, even if you already received a notice. Read [the request](#answer-or-cancel-a-worker) with `task show`, or check the pane if it shows none, before answering. To keep waiting after handling it, run `rexume task wait ID --seen EPISODE` with the returned `blocked_episode_id`. A blocked notice needs no acknowledgement.

With two reviews in flight, `rexume task wait ID1 ID2 --any` lets you read the first finished review while the other continues. Use `--all` when you need both. Check each returned state and read the indicated round with `task show ID --round N`. After a timeout, check `round_created_at` and `worker_status` before looking at the pane.

Only the current owner can run `rexume task handoff ID --to BLOCK`. The recipient finds the task in `task list`.

Codex can ask a question while it keeps working. To check for these questions while waiting, use `rexume task wait ID --questions`. On exit 4, inspect the worker's pane. The card may already be answered, skipped or gone. Leave it alone if someone else is using the pane. Answer only within the authority you already have, then keep waiting for the result. If you were busy or restarted, check the screen yourself. Rexume never queues these hints or replays earlier questions.

Rexume [sends no notice for time passing](design.md#limits). A worker that stays `working` in a command that never returns leaves its round `running`, like one doing long work, and the orchestrator hears nothing while that lasts. An orchestrator that must not wait indefinitely runs `rexume task wait ID --timeout SECONDS` and reads the worker's pane when [the timeout passes first](cli.md#task).

Until the task is released, Rexume keeps watching the worker after its result is acknowledged. A dialog it stops on later gets the same notice. A turn it finishes on its own gets a notice that the turn is unread, which `rexume task next ID` takes. Such a dialog or turn may come from you working in the worker's pane, so the notice asks the orchestrator to read the pane first.

### Answer or cancel a worker

When a worker waits for a permission, `rexume task show ID` prints the request and its options in `worker_blocked.input_request`. The orchestrator can answer it, or stop the running turn, without typing into the pane:

```sh
rexume task answer ID REQUEST OPTION
rexume task cancel ID
```

| Worker | Answer | Cancel |
| --- | --- | --- |
| Claude Code | [Allow once or deny](#claude-code-permission-requests) | Yes |
| omp, OpenCode, `rexume acp` | Any option offered | Yes |
| Pi | No | Yes |
| Codex, Antigravity CLI | [No](design.md#limits) | [No](design.md#limits) |

Where the table says no, or Claude Code is [too old for it](setup.md), use the pane. You can answer there in any case, and the first answer is used. The commands print [how far they got](cli.md#controls). A cancelled turn ends its round as `cancelled`, and a request it had taken in is not sent again.

### More work for the same worker

Send a new prompt with `rexume task send ID --message-file PATH`. Rexume delivers it to the worker's conversation without typing into the pane. The result is the turn that answers it.

A prompt sent while the worker is still on a round waits as the next round. It goes out once that round ends. The orchestrator need not hold the prompt until then.

Collect a turn the worker ends on its own with `rexume task next ID`. This includes interim reports while it waits for CI.

When the orchestrator no longer waits for a round, run `rexume task abandon ID`. It ends that round without touching the worker. Use it, for example, when a worker never takes its prompt in. An answer the worker gives later is still collected with `task next`.

### Results written to a file

Register a non-interactive run that writes its result to a file with `--result-file PATH` instead. The file becomes its result once the run exits 0. It [must hold nonempty UTF-8 text of at most 1 MiB](cli.md#task).

### Past tasks

`rexume export` prints every task and restore Rexume has recorded as [JSON Lines](cli.md#export). That includes the tasks the daemon has [archived](cli.md#task), which the task commands no longer find.

## Known limits

### Shell input

Rex starts a shell in every restored pane, or a program its own rules resume. It offers no way to start the program Rexume chooses there instead, so Rexume types its line into that shell. You can start typing between Rexume's check and the line.

The line begins with Ctrl-E and Ctrl-U. These clear what you typed instead of running it with the line. At a zsh or bash prompt, Ctrl-Y brings it back.

In a vi keymap, Ctrl-U clears only what stands before the cursor. Text you typed and then moved back before stays on the line and runs with it. A shell left in vi command mode takes the line as commands. The conversation does not reopen.

At a prompt, Rexume reads what stands before the cursor and the rows below it. A prompt that does not end in a space keeps the pane waiting. Text after the cursor on its row is left to the line. The line clears it or, in a vi keymap, runs it as described above. In zsh, earlier lines of a command of several lines run with the line when the cursor is after a blank on a later one.

Rexume waits for the terminal to leave canonical mode, as it does when the shell's line editor starts. If the terminal stays in canonical mode, as it can when a startup file asks a question or line editing is disabled, Rexume leaves the pane alone after 30 seconds.

### Panes and server state

A close carries no reason. Rexume treats every close on a live server as yours, including one an app or script made.

Rex has no conditional close. A person can start typing between Rexume's check that a worker's pane is unused and the close. Text typed into a worker's input box and not sent does not count as use, since Rexume reads a conversation's turns and not its editor, so a draft there closes with the pane.

Rex has no per-pane notification audience. Rex for Mac mutes a whole tab, in one app at a time. The skill therefore mutes each new worker tab on every Rex app attached to the session before the worker runs there, which requires Remote Control on that app. A muted tab still shows its workers' status, and the orchestrator still receives a registered task's notices. A worker that shares a tab with your conversation alerts you like any other pane. So does one in an app that attaches later or could not be muted. The orchestrator reports each app where muting the tab failed. The orchestrator unmutes a worker's tab only if you ask and no other worker shares it.

A detached worker whose task is never released stays open. Rex restores its pane and Rexume reopens its conversation at every restart. When the orchestrator is done with the worker, it [releases the task](#read-acknowledge-and-release). To close a detached pane yourself, find it by its `placement` in `rex block ls -s SESSION --json` and run `rex block close BLOCK`.

`rexume task add` refuses a worker whose pane runs on another machine than the Rex server. Rexume follows a worker through this machine's files and processes.

Rex saves its sessions about a second after a change. A pane opened or closed within about a second before a crash comes back as it was before that change.

### Claude Code messages

The Claude Code plugin submits every message on a conversation's messaging socket that starts with a Rexume token as your own prompt. It does not check that Rexume wrote it. Another session's model can forge such a message and bypass the approval your inbound-message rules would require. A session that can run commands could reach the conversation through `rexume task send` anyway. A forged message can neither cancel a turn nor answer a permission request.

Without that submission, Claude Code applies [its inbound-message rules](https://code.claude.com/docs/en/cross-session-messaging#control-inbound-messages) to Rexume's notices and requests. They carry no permission class. The rules apply when the plugin is disabled, [Claude Code is too old for it](setup.md), or the session started before it was installed. They also apply while Claude Code refuses plugins' prompts after you stop a turn, until you type again.

With `crossSessionInbound` unset, a session that prompts for permissions receives the messages. One that bypasses permission prompts holds each for your approval. It drops the message when you deny it or leave approval unanswered for [`dialogExpiry`](https://code.claude.com/docs/en/settings-reference#dialogexpiry), five minutes by default. `hold` holds messages until an `accept` applies. `refuse` drops them before the plugin sees them.

A held request that is dropped is never delivered. Its round stays unfinished until the orchestrator abandons it or the worker's pane closes. Rexume never sends it again.

Setting `crossSessionInbound` to `accept` receives messages without approval. It also lets that session's other cross-session messages through. Rexume does not change the setting.

### Claude Code permission requests

In a Rex pane, the plugin keeps one small `rexume` process running while a permission dialog is open, so that the conversation's orchestrator can read the request and answer it. The dialog stays usable. The first answer counts, and the process then ends. The orchestrator can allow the request once or deny it. When auto mode's safety check flagged the call, as when Claude Code asks after several flagged calls in a row, the request's title says so and gives the check's reason.

A subagent's request, a question, and a plan's approval are answered only in the pane.

### Claude Code turns

In a Rex pane, the plugin keeps one small `rexume` process running while an interactive conversation is open, so that its orchestrator can cancel a turn.

Rexume does not learn that you interrupted a turn. Claude Code runs Rexume's hook for a prompt before another `UserPromptSubmit` hook of yours can reject it. Rexume cannot tell these cases apart.

A worker whose turn you interrupt, or whose request your hook rejects, keeps its round open until it takes other input or the orchestrator runs `rexume task cancel`. The round then ends as `cancelled`. `rexume task abandon` stops waiting for it.

When auto mode's safety check keeps giving no verdict, Claude Code stops the turn. The round then ends as `failed`, or as `cancelled` when the next prompt was recorded first.

A `Stop` hook of yours that makes Claude Code go on after it finished responding leaves the conversation `working` with an answer in its record. A restore after the server stops then continues the conversation. This also happens if the server stops between a finished answer and Claude Code's `done` status.

### Claude Code providers and launchers

A provider variable your shell exports to every program looks like one set for a single `claude` launch. This includes `AWS_PROFILE` from a shell profile. The conversation therefore reopens with the value it was started with, even after you change the profile. That lasts until you start the conversation again yourself.

A launcher that chooses the provider or account without [declaring its command](cli.md#a-launchers-command) is run again as `claude`. The conversation reopens with whatever the launcher then chooses by default.

### Codex messages and skills

Codex holds queued messages while a conversation's last turn was interrupted and no turn has run since. A notice or request waits until someone gives it input. This was observed on Codex 0.164.0. [openai/codex#56914](https://github.com/openai/codex/issues/56914) asks Codex to show when it holds them.

Codex 0.167.1 passes over a `SKILL.md` that is a symbolic link when it looks for skills. It does not load Rexume's skill if the stub links elsewhere, such as to a file in a dotfiles repository.

### Antigravity CLI

Start `agy` in a pane or use `rexume task start --key review --title Review --interactive -- agy -i 'Review the diff'`. Use the standalone TUI. A shared server (`agy --server`) manages its own conversations and is outside Rexume's restore and task support.

When you open a conversation by hand, fork it or switch conversations, start a turn before relying on Rexume. Until then the pane can still be associated with the previous conversation. Rexume can reopen that one instead.

A worker returns its final answer and reports when it needs permission. Use the pane to answer or cancel. For `task answer` and `task cancel`, start the worker with `rexume acp 'Review the diff' -- agy acp`. Denying a permission there can end the round as `completed` with an empty answer.

In the native TUI, `task send` and owner notices arrive as system messages. The pane shows the reply but can omit the message itself. Check the request or notice in `task show` before sending anything again.

### OpenCode turns

OpenCode's background service runs a session's turns whether or not a pane shows it. Closing a worker's pane ends its open round as `worker_closed`, but the turn that round waited for goes on.

A subagent goes on after its parent's turn ends or is cancelled, and can then wait on a permission. The parent's round finishes all the same. `rexume task show` prints the request under `worker_blocked`, and the orchestrator can answer it.

A task belongs to the OpenCode session that registered it, even when the TUI shows another session or its home screen by then. Its notices wait until a pane shows that session again. Task commands from a session Rexume has not recorded, such as a subagent's, are refused.

A pane reopens the OpenCode session it showed last, also after the TUI went back to its home screen, as `/clear` and `/new` do.

### Agents under `rexume acp`

A permission such an agent asks for shows in its pane. Press Tab, then the key next to an option. A worker's orchestrator [can answer too](#answer-or-cancel-a-worker). Ctrl-C on an empty line cancels the turn, and pressed again closes the agent. The [command reference](cli.md#acp) lists the keys.

These conversations reopen after a restart when the agent supports the protocol's `session/load` or `session/resume`. Otherwise their panes keep the shell. The agent starts with the command line it had, so options you changed while it ran may be lost.

When the agent can no longer open the session, the pane shows its error and returns to the shell, and a task's round ends as `failed` with that error. Start a new conversation to go on.

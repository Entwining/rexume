# Runtime-specific behavior in Rex

## Claude Code host

When the sandbox refuses the server socket, `rex` fails with `operation not permitted` before submitting anything, so that failure is not an uncertain result: report it as a sandbox configuration gap. `Bootstrap failed: 5` means the server was not running and the sandbox kept `rex` from starting it: open the Rex app, or run that one `rex` call outside the sandbox. Do not hide socket errors with `2>/dev/null`.

For a foreground `rex wait --for`, set Bash's timeout above that duration and within the tool limit. A Bash call moved to the background keeps running: retain its task ID and output-file path and follow its completion notification. While that wait remains active for the same target, do independent work or yield instead of starting another wait or polling loop. Before replacing a wait whose result is unknown, reconcile the host task and establish that it ended; neither a lost connection, a missing receipt, nor the target's reported status establishes that.

## Claude Code participant

`claude -n '<participant>' '<task>'` starts an interactive session with the participant in its terminal title; `claude -p '<task>'` runs non-interactively and prints nothing until it finishes. Set effort with `--effort <level>`.

`env CLAUDE_CODE_PROMPT_CACHE_TTL=1h` before `claude` in the launch command requests an hour of cache retention for the conversation on any route that supports it.

## Codex

`codex --no-daemon -c 'tui.terminal_title=["activity","model-name","thread-name"]' '<task>'` starts an interactive session with the model and thread name in its terminal title. `--no-daemon` keeps the hooks in the worker's pane so Rexume can follow it. Leave the screen mode to Codex so its fullscreen transcript can fold completed activity and show local images.

`codex exec '<task>'` runs non-interactively, shows its progress in the pane, and with `-o <file>` also writes its final message to a file; outside a Git checkout it exits at once unless given `--skip-git-repo-check`, even in a directory its configuration trusts. Set effort with `-c 'model_reasoning_effort="<level>"'`.

Codex takes neither `rexume task answer` nor `rexume task cancel`. Answer its dialogs on the screen and interrupt a turn with `esc`. After an interrupt Codex holds queued messages, a `rexume task send` included, until it gets input in the composer.

Codex's configured permissions are the profile `default_permissions` selects. `-s`/`--sandbox` substitutes legacy sandbox settings for that profile rather than narrowing it, and where it takes effect, read-only also disables the profile's network access.

### Answer a question card

Codex can ask a question while its turn keeps running. To catch new questions from one interactive worker, use `rexume task wait <id> --questions`. On exit 4, check the pane. If the card is gone, send no keystrokes. After answering or skipping the question, wait again for the result.

A collapsed card shows no options. Open it with the key the card names, sent through `rex send-key`, then answer under the dialog rules in `agents`: choose an option, or paste free text into its free-text option, and submit; the reply is bound to that question. Enter pressed in the main composer instead removes the card and arrives as an unbound message, and Rex does not refuse that input. The card disappears when the asking turn ends; deliver an answer that arrives later, such as the user's, as next-turn input.

### Queue or steer a busy agent

While Codex is running a turn, choose between queueing for the next turn and steering the active one. To queue on this machine, including while a question card is pending, use `codex queue`, which writes to the queue database under `CODEX_HOME` without touching the composer. Use the thread's verified native UUID from Codex itself; pane labels, block IDs, and titles are not thread IDs.

```bash
codex queue --thread <verified-session-uuid> --message '<follow-up>'
```

To steer an unblocked running turn immediately, with no question card pending, submit the message in the composer.

Retain thread and message receipt IDs. Queue acceptance proves enqueueing, not consumption: a required result needs the new message's response. For a recipient under another `CODEX_HOME` or on another machine, or after an explicit rejection before enqueueing, steer only when mid-turn delivery is acceptable and no card is pending; otherwise follow the turn until it settles and prompt then. An uncertain queue or submission result requires reconciliation before this fallback or any retry.

## Pi

Take both `--provider` and `--model` from the same `pi --list-models` row and pass both: a default provider does not prevent model-only resolution to an unauthenticated built-in provider.

`pi --tui-mode fullscreen --name '<participant>' '<task>'` starts an interactive session on the alternate screen with the participant in its terminal title; `pi -p '<task>'` runs non-interactively and prints nothing until it finishes. Set effort with `--thinking <level>`.

`env PI_CACHE_RETENTION=long` before `pi` in the launch command lengthens the cache where the provider supports it, to an hour on Anthropic models; what it gives on other providers varies with their API.

While Pi is working, a message entered and submitted with `enter` steers the active run after the current tool batch. To queue a follow-up for after the run instead, confirm on the screen that the editor is empty, then send the paste and `alt+enter` in one write:

```sh
jq -n --rawfile t "$text_file" '{parts: [{paste: ($t | rtrimstr("\n"))}, {key: "alt+enter"}]}' |
  rex block call -s "$session" -b "$block" input -
```

Where `rexume task cancel` cannot be used, abort a running turn with `esc`; Ctrl+C clears the editor. Editor-only slash commands start no turn, so verify them on the screen.

An idle prompt can mean completed or never delivered: reconcile the submitted task with its actual answer or receipt, collect completed output, and resend only after proven non-delivery or when a repeat is harmless; otherwise report the ambiguity.

## Antigravity CLI

Start a worker with `agy -i '<task>'`, for a single answer too. Set effort with `--effort <level>`. Rexume tracks only the standalone TUI and skips launches with `--settings`. After a manual resume, fork or switch, agy reports the conversation only on its next turn. A `task send` or notice reaches agy as a system message and the pane may show only its reply. Answer permissions and cancel in the pane. When the owner needs either control, launch `rexume acp '<task>' -- agy acp` instead. A denied permission there can give a completed round with an empty result.

## Other agents through `rexume acp`

`rexume acp '<task>' -- <agent command>` runs an agent that speaks the Agent Client Protocol as an interactive conversation. The agent's own help names the command for that mode. With `task start`, each program has its own `--`:

```sh
rexume task start --key <unique-key> --title '<participant>' --interactive -- rexume acp '<task>' -- qwen --acp
```

A flag you pass for the model, effort, or permissions is the agent's own and goes into its command. Rexume saves that command to reopen the conversation, so keep secrets out of it. An agent that is not signed in fails its first round; the user signs in with the agent's own program. Use `task send`, `task answer`, and `task cancel` as for other workers. In the pane, Tab and then an option's key answers a permission, and Ctrl-C on an empty line cancels the running turn or, with none running, closes the agent. The conversation reopens after a Rex restart only when the agent supports `session/load` or `session/resume`.

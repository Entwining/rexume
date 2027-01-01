# Coding agents in Rex

## Choose how the agent runs

Reuse a live agent only when the user asked to continue or message it, or this task started it, and its role and context still match; a new participant or a new question needs a new pane and a fresh conversation. A conversation whose context is mostly used, or whose prompt cache has expired, costs more to continue than a fresh agent given a self-contained brief, so continue it only when the work needs what only that conversation holds.

Run the agent natively non-interactively unless the task needs it interactive after launch: process exit ends the wait, and the answer is the tool's output file, which the task registers as its result. When the runtime's non-interactive run only prints its answer, ask in its task for the answer in that file.

Start an interactive session instead when the user wants to watch it work, interject, or take over, since some runtimes print nothing until a non-interactive run finishes; when the task already plans more turns with the same participant, such as re-checking your fixes or a discussion round, so that later prompts reach the conversation that holds the context; when the worker must stay alive to end further turns on its own for `task next`; or when its conversation must continue after a Rex restart, since Rexume reopens only interactive conversations. Do not split known multi-turn work into fresh non-interactive runs. Have the agent's terminal title name the participant, because a program's title replaces the pane label in the Rex header.

Ask the worker to write the full answer once. For a registered interactive task, use the final reply unless the answer belongs in a file. Rexume collects it from the session record even in a detached pane or when the answer spans several screens.

When collecting directly without a Rexume task, choose the source before sending each turn. Use the requested answer file or the matching turn in a verified native session record. Rely on stdout or terminal capture only if it returns the whole answer. A fullscreen capture shows only the current screen. If none can reliably supply the answer, ask the worker to write it to a distinct absolute Markdown path for that turn in this task's temporary directory.

If the runtime saves the final reply to a file, keep the full answer in that reply. If the worker writes the file itself, ask for only the conclusion and path in any accompanying reply. For direct collection, read the file on the host that wrote it after the turn finishes. A missing or partial file leaves the result uncollected.

Start the agent in the permission mode and sandbox its own configuration selects. Pass no flag that changes either unless the user names that mode, not even one that looks safer, such as plan, read-only, or accept-edits: the configured mode is the one set up to work without someone answering prompts, and another can turn off its sandbox or automatic review and stop it on every read or command. What limits a read-only assignment is its task text.

When the agent asks for approval of ordinary work, such as reading a file or listing a directory, check which mode it is in, since a mode can also be unavailable at startup. If that is neither the configured mode nor one the user named, restart it in the configured one instead of approving its requests one by one. An approval it cannot obtain is a blocker: decline the request and have the agent go on without it, or stop the agent and report, rather than leave it waiting on the dialog.

Parallelize independent work. Serialize writes to the same checkout or use separate trees. Coordinate steps that share a mutable output, a live desktop or a measurement that needs a quiet machine. A test can still depend on the executable it started. Before duplicating a run, check its owner, inputs and coverage. Keep required independent checks and intentional concurrency.

If several jobs could overload the same host, budget CPU and memory before starting or assigning them. Count your own jobs and those already assigned. In each affected brief, set a concrete limit on parallelism within and across commands. If heavy steps would still exceed the budget, assign just those steps as capacity frees up. To give the go-ahead with `task send`, use a local interactive task and have the worker end its turn when ready.

Commands that read a credential store or open a browser sign-in can stack prompts on the user. Run them one at a time across all participants. Launching already signed-in agents is fine. Tell helpers which resources and approvals they share.

## Resolve the runtime, model, effort, and cache

A model name is not an executable. Use the runtime the user names; otherwise prefer the model vendor's installed agent when it offers the model, then another installed runtime whose usable-model listing includes it. For Pi, inspect `pi --list-models <search>`. If no route works, report those checked and ask; one missing model-named CLI does not exhaust the routes. Rexume integrates Claude Code, Codex, Pi, omp, OpenCode, and Antigravity CLI (`agy`). Start another agent that speaks the Agent Client Protocol with `rexume acp`, as `runtimes` shows, because an interactive task cannot follow it otherwise.

Pass a model ID the user gives exactly as given, even when the runtime has no usable-model listing to find it in. For a name that is not an ID, use the single ID that configuration or the usable listing pairs with it, or a native alias, and if it remains unresolved or ambiguous after those checks, ask one question rather than guessing.

Use the reasoning effort the user names; otherwise decide it per participant, moving from that model's default only for a reason its task gives: lower when the task is bounded and fully specified and you will check the result, higher when it must trace complex logic, weigh trade-offs, or find what others missed. Reserve the top levels for the hardest long work, because each step up lengthens turns and the waits that collect them. Pass the level at launch when the runtime has an effort flag, since a launch without one takes a configured default instead of this decision.

A later prompt reuses the conversation's prompt cache only within the provider's retention, often five minutes. When the planned follow-ups will come later than that but within a longer retention the runtime's section lists, as when they wait for fixes you make, launch with that retention; keep the default for one-shot runs, quick exchanges, and follow-ups that would outlast both, because a longer retention can cost more to write.

## Answer a dialog inside an agent you started

Capture an interactive agent's screen before its first prompt: a dialog may already be showing. A dialog in someone else's agent belongs to the user. A question the model of an agent you started raises is a dialog you answer too, and a Codex question card, described in `runtimes`, shows no options until opened. Identify the intended and selected options and navigate without submitting until the whole option list is visible; never confirm unseen options.

When `worker_blocked` in a task list, single wait or `task show` holds an `input_request`, judge it by its `title` and `input_preview`, capturing the pane too when the preview is missing or `truncated`, and answer with `rexume task answer <id> <request-id> <option-id>` instead of keys. A dialog without one, or whose `answerable` is `false`, is answered on the screen.

Answer only within the task's authorization, with no uncleared stop under the host's authority rules and no answer only the user holds. Without shared rules, require an undoable action visible only to the user, or specific user direction clearing the otherwise-stopped effect. Judge the action enabled, not the keypress; do not spend a helper's permission boundary. Any offered option may be chosen under this rule, but one that lasts beyond this request, such as an option of kind `allow_always`, or that the user would not expect needs the user's authorization. A call that Claude Code's auto mode flagged, as the request's title or the pane says, is not yours to allow unless the user already authorized that action: ask the user, or deny it and redirect the worker. Resolve a model choice from the requested or configured ID; ask only for an undelegated material choice.

A folder trust prompt for the agent's checkout falls under that rule, since accepting it changes what may run without approval: it enables that checkout's project configuration, such as settings, hooks, permission rules, and extensions. Where the runtime raises a separate hook review, its trust option lets every listed hook, including hooks from user configuration, run outside the sandbox: continue without trusting them and report them. Do not start the agent from another directory or strip its configuration to avoid either prompt: the agent can keep its access to the checkout yet lose the checkout's instructions and configuration.

Decline optional onboarding or configuration offers, such as `Teach auto mode about your environment?`, with their visible defer option, not a settings-writing option or an assumed Escape binding. Move to the chosen option with `rex send-key`, confirm it, and capture again after each key, because another dialog may follow.

Settle a worker's implementation question yourself from the task, the code, and what the user already said. When only the user can decide, ask in your own conversation, saying what each option leads to, and carry the decision back the way the question came: into the open request or dialog, or with `rexume task send` when the worker ended its turn to ask, since a request sent while a dialog blocks the round waits behind it. If the user must act in the worker itself, as for a sign-in, show its running pane as the guide's "Launch" describes and name its tab and the exact dialog. Let unblocked participants continue.

When a worker can go on only by changing what the user set or would pay for, such as the model, the account, or the scope, or only after a wait the user would notice, such as a quota that resets in hours, tell whoever gave you the work before you go on with the rest, with the choices and, if known, the reset time. Tell the user in your own conversation; when an agent started you as its worker, end your turn with that report while your other workers run on. If the user already said what to do in that case, do that and no more, and mention it in your result.

## Read what an answer or a cancel did

`rexume task answer` and `rexume task cancel` print a `state`:

- `confirmed`: it took effect. A command a cancelled turn had started can still be running.
- `pending` or `claimed`: not known yet. Repeat the command, a cancel with `--turn <turn>` from its output, which reads the state and sends nothing twice. A Claude Code worker's cancel that is still `pending` then has nothing to take it up: if the screen shows that turn running, interrupt it with `esc`, and end the round with `rexume task abandon <id>` if it stays open.
- `closed`: the request or turn was over, answered by someone else, or, with `queued_prompt`, not safe to cancel because a queued message would be lost. Read `task show` again and leave the pane alone.
- `unsupported`: nothing was sent. Act in the pane under the rules above, unless `reason` leaves the request to the user.
- `unknown`: it may have taken effect. Never answer or cancel again, in the pane either, before the screen and `task show` show that it did not.

## Deliver a prompt

Prompt a task's worker with `rexume task send`, as the guide's "Continue or release a task" shows, so that its answer becomes a round's result. The rest of this section is for an agent that is not a task's worker, and for a message that must reach a worker inside the turn it is running.

Choose delivery-only or required results before submitting. Enter the prompt itself as a paste, as the guide's "Send input to a running program" shows. Never paste another task into a busy editor.

When the target is working, deliver without waiting for it to go idle: Claude Code queues a message entered while it works, and Codex and Pi have their own queue and steer paths, in `runtimes`; for any other runtime, wait for the active turn to settle before prompting. For parallel work, confirm each receipt on the screen or in the queue command's output, then dispatch the rest of the batch before collecting.

## Complete the requested outcome

- Delivery-only finishes when the intended agent shows the exact message accepted, reported as delivered or queued, not processed.
- Required results finish only after every required participant's actual response or blocker to the new message is collected and judged. Read each prompt's complete answer, including questions, blockers, and stated failures; reported program status is neither a turn receipt nor a verdict. If the latest reply still answers an earlier turn, or the screen shows the new message queued or running, wait again without resubmitting. After a timeout, read and keep waiting finitely while the live task continues, in this turn or through a background wait that resumes you; unchanged output alone does not prove a stall.

Ending the turn schedules collection only through something that resumes you: a Rexume notice for a registered task, a background command the host re-invokes you after, as Claude Code does for background Bash waits, or a new user message. Yield with outstanding work only at the user's direction or limit, a user-only dialog, a verified unrecoverable stall, an unavoidable host limit preventing further waits, or a pending notice or background wait that resumes you.

## Run a panel

Use a pane when a participant needs a different agent binary or model vendor, the user needs to watch or take over its session, or asks for one; equivalent in-process subagents save screen space for other participants when available. One round asks one question. Give every participant the same self-contained brief, start fresh agents in new panes, verify they did not resume old conversations, and use distinct labels across simultaneous rounds.

Freeze the checkout, or a named base plus the complete uncommitted diff, before dispatch and leave it unchanged through the round; changed inputs make verdicts incomparable. Keep other participants' answers out of briefs and the working directory until comparison. The brief must prohibit reading their panes, sessions, or verdicts: exposure invalidates independent confirmation, so disclose affected results. Put outputs in this round's own directory.

Tell each participant what to compare and ask for a complete written verdict. Dispatch the whole batch, confirm each delivery, then collect every assessment under the completion rules in "Complete the requested outcome"; a dialog in one participant must not prevent dispatch to the others. Attribute each finding to the runtime and model you launched, not to the model's account of itself, which can be wrong, and distinguish agreement from disagreement. For a discussion follow-up, quote the other positions verbatim, because participants share no conversation context.

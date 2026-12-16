---
name: rexume
description: Orchestrate visible terminal work in Rex, the terminal multiplexer app - coding-agent CLIs run in panes as helpers, panels, or cross-vendor reviewers with their results collected through Rexume tasks; commands and services the user wants to watch or take over; Rex sessions, tabs, panes, terminal output, and the Rex app's interface. Use for every Rex task, together with Rex's own `rex` skill, whose guide this skill extends; also use when a task needs a coding agent from another CLI or model vendor, such as a cross-vendor review, consultation, panel, or delegated work, or the user wants to watch or take over a command or agent. Not for the agent's own in-process subagents or commands that need no visible terminal.
---
<!-- Written by `rexume install`, which keeps it current; `rexume uninstall` removes it. -->

Run `rexume skill show` on its own and read the entire result before requesting Rex's guide. In Codex Code Mode, use a separate `functions.exec` call for each guide because commands in one call share an output limit. If either guide is truncated, read the missing parts before using Rex.

Follow the guide printed by the installed Rexume. It describes that version's commands and tells you which `rexume skill show TOPIC` to run before each action.

If `rexume` is not found, Rexume is no longer installed: orchestrate with Rex's own guide alone.

When `rexume task add --result-file` refuses a run whose program already exited, its error now says how the program ended, with its exit code or that a signal ended it, and gives the `rex capture` command that shows the program's last output.

The guide now tells orchestrators to pass `--skip-git-repo-check` when they start `codex exec` outside a Git checkout, without which Codex exits at once there, even in a directory its configuration trusts.

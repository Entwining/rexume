## Changed

- A busy Claude Code orchestrator now hears during its turn, after a tool call, that a worker is blocked or that its round failed. Before, it heard when the turn ended. Results still arrive between turns. This needs Claude Code 2.1.333 or later, and a conversation that was open before the upgrade needs to be reopened first.

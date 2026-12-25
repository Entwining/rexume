## Changed

- Every machine with Rexume can now run [remote workers](https://github.com/Entwining/rexume/blob/main/docs/cli.md#remote-workers) for your other machines paired in Rex, starting with this upgrade. `rexume install --remote` is gone, so remove the flag from any script that passes it. Both machines still need the same Rexume version. A paired machine could already run programs through Rex; to keep one out, remove its pairing there.
- A remote launch that fails says whether a worker was started, why it failed and what to do next. When the versions differ, it names both.
- The Rexume skill now has an agent report at once when a worker cannot go on without another model or account, a payment, or a wait of hours, also from a worker that runs workers of its own. If you said beforehand what to do, it does that.

## Fixed

- An orchestrator now hears about a worker that stops before its conversation starts. A dialog such as a folder trust prompt or a sign-in sends a blocked notice, and an agent that exits there ends its round as failed. Before, `rexume task wait` kept waiting.
- When `agy` gives the error that ended a round, the round's `note` now includes it.
- The Rexume skill now asks workers to write their answer once. Workers that write a separate report give just the conclusion and file path in their reply.

## Changed

- Building Rexume from source now requires Rust 1.101.0 or later.
- When several jobs could overload one machine, the Rexume skill now asks the coordinator to divide the available capacity or stagger just the heavy steps. Other work can proceed in parallel.

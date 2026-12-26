# Testing the CLI

Run `./scripts/check.sh` with local sockets available. The CLI suite uses
a private temporary directory and the Rust fake example as Node, Claude
and Codex. Run recovery tests with `cargo test --test cli recovery::`.

Add a case to the command's module under `tests/cli`. Register a new
module in `tests/cli/main.rs`. Use `Sandbox::new()` and write inputs under
`sandbox.path()`. Use `sandbox.run` for normal calls, `input` for piped
input or `command` for explicit child settings.

Queue one `Step` per expected external invocation in order. For recorded
provider output, copy existing event shapes into a behaviour-named JSONL
file in `tests/fixtures` and assign its bytes to an output step.

```rust
let mut step = Step::new("claude", Action::Output, 0);
step.stdout = include_bytes!("../fixtures/claude-session-init.jsonl").to_vec();
let index = sandbox.expect(&step);
```

Run the command, check its complete output and status, then compare
`sandbox.call(index)` with the expected arguments and input. The sandbox
checks invocation counts, executable names and environment isolation at
teardown. A worker step waits for the stop marker. Use the retained-run
helpers for these tests so assertions wait for the worker's first output.

The CLI and runner fixtures share the Rust example in
`tests/common/fake.rs`. The harness asks the executable in `CARGO` for
the built example once per test process, including filtered test runs.
Each fixture links its program names to that executable. Keep the
runner's simulated clock for retry sequences.

For a new side effect, add a variant of `Action` in
`tests/common/protocol.rs`, implement its branch in the example, and
assert the recorded call and the resulting output or file in the test.
Use `Action::Output` for a response that only needs bytes and a status.

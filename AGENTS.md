# Working on agentbox

Keep the implementation simple. Read the affected code and its callers
first. Add files, crates and dependencies only when the change uses
them. Feel free to add a widely used dependency when it simplifies
the code. Avoid placeholders for possible future designs. Check
external CLI behaviour against the version in use.

During early development, support only the current Agentbox config and
storage formats. Do not keep unknown or legacy fields when reading saved
state. Revisit backward compatibility when the project hardens.

For larger changes, outline the files, public APIs, dependencies and
commit split before editing. Keep unrelated changes out of the diff.

## Rust

- Use Rust 2024.
- Write program logic, tests and test fakes in Rust. Use JavaScript only
  for the Gondolin SDK bridge, SDK tests and the dashboard's inline browser
  script. Use shell only for Gondolin's guest image hooks and small
  developer scripts such as scripts/check.sh.
- Avoid explicit lifetime annotations.
- Keep code flat. Use early returns, `?` and `let ... else` instead of
  nested branches. When a `match` or `if` would nest more than two levels,
  move the inner step into a named function.
- Keep the module tree flat: one file per module. Add a module directory
  only when one module needs several files.
- Keep module-local items private. Use plain `pub` for items shared
  across modules. Avoid restricted visibility such as `pub(super)`
  and `pub(crate)`.
- Group values that travel together in a struct. Use methods for
  behavior that depends on the type's data or rules. Keep stateless
  utilities and short orchestration steps as free functions.
- Name functions for their action and variables for the values they carry.
  Use distinct names when a function and a value appear in the same scope.
- Keep short, single-use steps in their caller when that makes the flow
  easier to follow. Extract helpers for shared logic or distinct operations.
- Use named error enums for runtime failures. Avoid `Box` and
  ownership workarounds that add complexity without a demonstrated need.
  Avoid types or enums that only convert between other types.
- Keep each command's arguments and handler in `src/commands/<command>.rs`.
  Put logic that several commands share in a top-level module named for
  its domain, not in another command's file.
- Write each piece of logic once. Build shared struct values in one
  constructor, and remove code that has no caller.
- Deny warnings and Clippy pedantic lints. Scope any justified lint
  exception to the item that requires it and explain why.
- Keep consecutive imports together without blank lines.
- Decode JSON into typed Serde structures. Build Rust values before
  serializing JSON at the output boundary.
- After imports and module declarations, group module-level constants and
  statics at the top, then declare structs, enums and other types. Group
  each type's impl blocks together and keep the types in that same order.
  Put entry points before their helpers and order functions and methods so
  calls read downward where practical. Keep inline test modules last.
- Use `thiserror` for runtime errors and include the operation that
  failed. Use descriptive assertions and `expect` messages for broken
  invariants. Reserve bare `unwrap()` for tests.
- Use `log` for diagnostics on stderr. Report fatal command errors once
  in `main`. Use `info` for milestones, `warn` for degraded operation
  that needs attention and `debug` for routine diagnostic details.
  Keep command results on stdout. Never log credentials, prompts or
  raw agent output as diagnostics.
- Name and document timeouts, retry counts and limits. Keep constants
  local to the function when only one function uses them.

## Documentation

- Start each module with a short `//!` summary, except inline test
  modules. List modules in the crate root once it has them. Document
  public items and fields.
- Document error and panic conditions when the signature and error type
  do not already make them clear. An error variant needs no doc comment
  when its message already explains it.
  Explain non-obvious decisions in short, complete sentences. Omit
  comments that repeat the code.
- Wrap source comments at 80 columns, including indentation and comment markers.
- Update documentation alongside code. Describe only what exists.
  Keep design proposals out of usage instructions.

## Tests and checks

- Test each new behaviour in the same commit. For fixes, verify that
  the regression test fails before the fix. Avoid redundant tests.
- Cover boundaries and failures. Derive limits from constants and
  assert exact validation errors. Test malformed and truncated inputs.
- Give each test one behavior or failure to verify. Use a table for
  inputs that verify the same rule, and include the input in assertion
  failures.
- Order tests by the execution flow they cover. Keep related cases together
  and place test helpers below the tests that call them within each file.
- Keep tests deterministic and offline. Prefer local files and sockets.
  Use recorded fixtures or fake agents for repeatable session tests.
- Inline unit tests in a final `#[cfg(test)] mod tests` when the combined
  file stays around 500 lines or fewer. Name them
  `<function>_<situation>` and keep inline tests free of comments.
- Run `./scripts/check.sh` for the checks in CI `check`. It requires Taplo,
  rustfmt, Clippy and Node.js 22.19 or newer. It checks TOML and Rust
  formatting, runs strict Clippy, builds the project, runs the Rust tests
  and runs the offline Gondolin check in `tests/gondolin-clean.mjs`.
  Report skipped or failed checks. Never weaken checks to get a passing result.
- Mutation-test changed logic with `cargo mutants --in-diff <diff-file>`.
  Add a focused test for each viable, non-equivalent surviving mutation
  and rerun the mutation check. Manually mutate meaningful cases the
  tool misses. Report equivalent, unviable and skipped mutations.
- Pure logic (parsing, validation, formatting, state transitions) is covered
  by inline unit tests. Anything that runs processes or touches run state
  is covered by integration tests through the binary and the
  shared harness. Keep simulated timing sequences in the runner tests.
- Cover user-visible behaviour through the binary. Avoid repeating unit
  coverage unless a distinct external effect needs a test. Exercise page
  and route behaviour on a bound dashboard server in the module tests.
- Assert exact values: full stdout, exit code, recorded argv and the
  contents of state files. Use substring matches only for text agentbox does
  not control, such as OS errors. Use targeted HTML assertions and at
  most three full-page snapshots.
- Every external call is asserted through the fake's invocation log, not
  inferred from side effects.
- Tests are hermetic: no network, no real agents, no KVM, no host
  environment, no wall-clock or time-zone dependence, and no fixed ports
  (bind to port 0). Only the dashboard bind-failure test may hold 8765.
  They must pass when run in parallel and in any order.
  Never call `std::env::set_var` in tests; set the environment on the child
  `Command`.
- Synchronise by polling with a named timeout constant, never with a bare
  `sleep`.
- Name integration tests `<command>_<situation>` and unit tests
  `<function>_<situation>`. Each test checks one behaviour or one failure.
  Use a table for inputs that check the same rule, and include the input in
  each assertion message.
- Keep VM tests outside `./scripts/check.sh`. The CI `vm` job runs
  `signed_out`, including `tests/gondolin-isolation.mjs`. Run `signed_in`
  by hand with disposable tasks as described in `docs/TESTING.md`.

## Git

Use short kebab-case branches off `master`. Never force-push `master`.
Draft branch and commit names at handoff. Only commit when asked, using
`git commit -s`. Keep build output and secrets out of Git.

Keep each commit focused, buildable and tested. Separate preparatory
refactors from behaviour changes. Use a subject of at most 70 characters
without a trailing full stop, such as `docs: describe the project`. For
tree-wide changes, omit the prefix and capitalise the first word.
Use a body only when the reasoning needs explanation. Wrap it at 72
columns. Omit tool attribution.

Update this file in a separate `agents:` commit when lasting conventions
change. Leave one-off decisions out.

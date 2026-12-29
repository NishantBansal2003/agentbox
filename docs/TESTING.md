# Testing Agentbox

| Where | What runs |
| --- | --- |
| CI `check` | `./scripts/check.sh` checks formatting, runs strict Clippy, builds Agentbox and runs the offline Rust and Gondolin tests. |
| CI `vm` | Builds a fresh guest image and runs `signed_out` with the static x86-64 musl binary on the host and in QEMU/KVM, including `tests/gondolin-isolation.mjs`. No account is needed. |
| Release on a `v*` tag | Runs both CI jobs, checks the tag and changelog, then builds and attests the archive and creates a draft GitHub release. |
| By hand | `signed_in` needs real Claude and ChatGPT subscriptions. Never store those sign-ins as GitHub secrets. |

Run `signed_in` before a stable release and whenever you change `login`,
`clean`, sign-in handling or the arguments passed to an agent. The automated VM
tests leave a few things for you to check by hand, including sign-out
during cleanup, live quota limits, live resizing, nested VMs and browser
refresh.

To run `./scripts/check.sh` locally, use Rust with rustfmt and Clippy,
Taplo, Node.js 22.19 or newer and access to local sockets. Run the
instrumented suite with `cargo llvm-cov --locked`.

| Feature | Automated checks | Real check or gap |
| --- | --- | --- |
| check, agent, model, effort and asset paths | Config tables, CLI diagnostics and recorded argv | VM boot, model acceptance needs an account |
| exec, workspace modes, references and host paths | Guest setup, CLI requests and locks | Both modes, open stdin, host isolation and persistent edits |
| start, stop, resume, CPU, RAM and disk limits | Lifecycle story, saved plan and resized requests | Signed-out restart |
| logs, health and dashboard | Follow, blockers, JSON, local HTTP and page snapshots | VM health |
| login and clean | Isolated commands, cancellation, rejection and recovery | Signed-out cleanup |
| attempts, timeout, session reuse and DONE | Supervisor transcripts, recorded CLI arguments and simulated clock | Signed-in result and interrupted task |
| Stalls, quota and expired sign-in | Backoff, checkpoint and diagnostic tests | Signed-out preflight |
| Kernel arguments and nested KVM | Launch settings and exec refusal | None |

## Real VMs

By default, `cargo test` skips both VM tests. To run them, follow the
[setup instructions](USAGE.md#set-up) and build a clean image. You'll need
absolute paths and read and write access to `/dev/kvm`. From the checkout,
choose a temporary folder with room for copies of the guest disk. Keep
its name short so QEMU's socket paths fit.

```sh
export AGENTBOX_SDK="$HOME/agentbox-tools/node_modules/@earendil-works/gondolin/dist/src/index.js"
export AGENTBOX_IMAGE="$HOME/agentbox-guest"
export TMPDIR="$(mktemp -d "$HOME/ab.XXXXXX")"
rustup target add x86_64-unknown-linux-musl
cargo test --locked --target x86_64-unknown-linux-musl --test real signed_out -- --ignored --nocapture
```

The next test **uses your subscriptions**. Use the same SDK and image to
prepare four new task disks and sign in to each one yourself. Never use
an existing task. The restart tasks wait for the test to write `go`.

```sh
cargo build --locked
export AGENTBOX_SIGNED_TASKS="$(mktemp -d "$TMPDIR/signed.XXXXXX")"
for agent in claude codex; do
  for kind in finish restart; do
    task="$AGENTBOX_SIGNED_TASKS/$agent-$kind"
    mkdir "$task"
    printf 'agent="%s"\n[gondolin]\nsdk="%s"\nimage="%s"\n' \
      "$agent" "$AGENTBOX_SDK" "$AGENTBOX_IMAGE" > "$task/run.toml"
    if [ "$kind" = restart ]; then
      echo 'Create $AGENTBOX_OUT/ready and wait until $AGENTBOX_OUT/go exists. Never create go yourself. On resume, continue if go exists.' > "$task/PROMPT.md"
    fi
    echo 'Write exactly hello with one trailing newline to $AGENTBOX_OUT/result, then create $AGENTBOX_OUT/DONE.' >> "$task/PROMPT.md"
    ./target/debug/agentbox login "$task" || break 2
  done
done
cargo test --locked --test real signed_in -- --ignored --nocapture
```

Check the output to see whether the test skipped any tasks that still
need a login. If you need a signed-in fixture, capture only the disposable
task you just ran, before cleanup. The commands below save raw logs on
your machine. Do not share them.

```sh
umask 077
for agent in claude codex; do
  task="$AGENTBOX_SIGNED_TASKS/$agent-finish"
  ./target/debug/agentbox exec "$task" -- "$agent" --version
  ./target/debug/agentbox logs "$task" > "$TMPDIR/$agent.private.log"
done
```

Keep only the smallest provider events needed to reproduce a behaviour.
Remove secrets, account details, URLs, headers, prompts, messages, tool
inputs and results, paths, hostnames and personal data. Replace session
and request IDs consistently. Record the CLI version and redactions.
Discard anything you cannot safely sanitize. Stop and clean each task
after reviewing results.

```sh
for name in claude-finish claude-restart codex-finish codex-restart; do
  task="${AGENTBOX_SIGNED_TASKS:?}/$name"
  ./target/debug/agentbox stop "$task" && ./target/debug/agentbox clean "$task"
done
```

## Release

The workflow marks a version with a hyphen as a GitHub pre-release.
The stable release needs its own version bump and changelog section.

1. Before a stable release, run [the signed-in VM test](#real-vms) with
   disposable tasks. This step is optional for a release candidate.
2. Set the package version in `Cargo.toml` and run `cargo check` to update
   `Cargo.lock`. Check that the Agentbox version matches in both files.
3. Write the release notes in [CHANGELOG.md](../CHANGELOG.md) under an
   exact version heading such as `## 0.1.0-rc.1`. Merge the changes into
   `master`.
4. From the merged commit, create and push a signed tag. For example, run
   `git tag -s v0.1.0-rc.1 -m "Agentbox 0.1.0-rc.1"` and
   `git push origin v0.1.0-rc.1`.
5. After CI passes, review the draft on GitHub. Check the notes, archive,
   `SHA256SUMS` and [build attestation](USAGE.md#download-a-release) before
   you publish it.

## Offline CLI tests

The signed-out fixtures record Claude Code 2.1.357 `auth status --json`
(stdout) and Codex CLI 0.180.0 `exec --json` (stderr) in a fresh guest.
Both exited 1. The older Claude session-init example has no recorded
version. Signed-in transcripts are still missing.

The CLI suite uses a private directory and a Rust fake as Node, Claude
and Codex. Run recovery tests with `cargo test --test cli recovery::`.

Add a case to the command's module under `tests/cli`. Register a new
module in `tests/cli/main.rs`. Use `Sandbox::new()` and write inputs under
`sandbox.path()`. Use `sandbox.run` for normal calls, `input` for piped
input or `command` for explicit child settings.

Queue one `Step` per expected external invocation in order. For recorded
provider output, save a sanitized capture in a versioned file in
`tests/fixtures` and assign its bytes to an output step.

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

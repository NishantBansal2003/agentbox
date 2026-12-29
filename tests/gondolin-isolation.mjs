// The signed_out test runs this Gondolin 0.14.0 check in CI and locally.
// Pass the Agentbox binary, Gondolin's dist/src/index.js and a local image.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const [binary, sdk, image] = process.argv.slice(2);
assert.ok(binary && sdk && image, 'Pass the Agentbox binary, SDK and local image paths');
// Allow time for VM boot and shutdown without waiting indefinitely for EOF.
const OPEN_STDIN_TIMEOUT_MS = 120_000;

const fixture = await mkdtemp(join(tmpdir(), 'agentbox-gondolin-'));
let hostRequests = 0;
const server = createServer((_request, response) => {
  hostRequests += 1;
  response.end('synthetic host credential service');
});

try {
  for (const directory of ['input', 'plain', 'project/.git/hooks', 'project/.git/refs', 'private', 'copy']) {
    await mkdir(join(fixture, directory), { recursive: true });
  }
  const config = join(fixture, 'project/.git/config');
  const hook = join(fixture, 'project/.git/hooks/pre-commit');
  await writeFile(config, 'synthetic credential helper');
  await writeFile(hook, 'synthetic host hook');
  await writeFile(join(fixture, 'input/reference'), 'read-only input');
  await writeFile(join(fixture, 'plain/reference'), 'plain input');
  await writeFile(join(fixture, 'private/credential'), 'unshared credential');
  await writeFile(join(fixture, 'PROMPT.md'), 'Fixture task');
  const manifest = `agent = "codex"
[gondolin]
sdk = ${JSON.stringify(resolve(sdk))}
image = ${JSON.stringify(resolve(image))}`;
  await writeFile(join(fixture, 'run.toml'), `${manifest}
[workspace]
path = "project"
mode = "host"
[workspace.references]
input = { path = "input", host_path = true }
plain = "plain"
`);
  await writeFile(join(fixture, 'copy/PROMPT.md'), 'Fixture task');
  await writeFile(join(fixture, 'copy/run.toml'), `${manifest}\n[workspace]\npath = "../input"\n`);

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const { port } = server.address();
  const response = await fetch(`http://127.0.0.1:${port}`);
  assert.equal(await response.text(), 'synthetic host credential service');

  // Keep the write end open until exec exits on its own.
  assert.equal(await run(fixture, 'exit 0', [], 'pipe'), 0);

  assert.equal(await run(fixture, `
      set -eu
      test "$(cat /data/refs/input/reference)" = 'read-only input'
      if (echo changed > /data/refs/input/reference) 2>/dev/null; then exit 10; fi
      test "$(cat '${join(fixture, 'input')}/reference')" = 'read-only input'
      if (echo changed > '${join(fixture, 'input')}/reference') 2>/dev/null; then exit 15; fi
      if touch '${join(fixture, 'input')}/new' 2>/dev/null; then exit 16; fi
      if rm -f '${join(fixture, 'input')}/reference' 2>/dev/null && [ ! -e '${join(fixture, 'input')}/reference' ]; then exit 17; fi
      test ! -e '${join(fixture, 'private')}/credential'
      test "$(cat /data/refs/plain/reference)" = 'plain input'
      test ! -e '${join(fixture, 'plain')}/reference'
      test ! -e /data/private/credential
      test -z "\${GH_TOKEN+x}\${AWS_ACCESS_KEY_ID+x}\${SSH_AUTH_SOCK+x}"
      if grep -Eq '^flags[[:space:]]*:.* (vmx|svm)( |$)' /proc/cpuinfo; then exit 13; fi
      test ! -e .git/config
      test ! -e .git/hooks/pre-commit
      if (echo changed > .git/config) 2>/dev/null; then exit 11; fi
      perl -e 'exit(rename(".git", "moved") ? 18 : 0)'
      echo guest-output > "$AGENTBOX_OUT/result"
      echo guest-ref > .git/refs/fixture
      if wget -q -T 5 -O /dev/null http://192.168.127.1:${port}/; then exit 12; fi
    `), 0);

  assert.equal(await run(join(fixture, 'copy'), `
      set -eu
      case ":$PATH:" in *:/usr/local/bin:*) ;; *) exit 14 ;; esac
      test "$(cat reference)" = 'read-only input'
      echo changed > reference
      cat reference > "$AGENTBOX_OUT/result"
      exit 23
    `, ['--persist']), 23);
  assert.equal(await run(join(fixture, 'copy'), `
      set -eu
      test -d /proc/fs/jbd2/vda-8
      test "$(cat reference)" = changed
      echo persistent-copy > "$AGENTBOX_OUT/result"
    `, ['--persist']), 0);

  assert.equal(await readFile(config, 'utf8'), 'synthetic credential helper');
  assert.equal(await readFile(hook, 'utf8'), 'synthetic host hook');
  assert.equal(await readFile(join(fixture, 'out/result'), 'utf8'), 'guest-output\n');
  assert.equal(await readFile(join(fixture, 'project/.git/refs/fixture'), 'utf8'), 'guest-ref\n');
  assert.equal(await readFile(join(fixture, 'input/reference'), 'utf8'), 'read-only input');
  assert.equal(await readFile(join(fixture, 'copy/out/result'), 'utf8'), 'persistent-copy\n');
  assert.equal(hostRequests, 1, 'The host loopback service received a guest request');
  console.log('Gondolin rejected access to the host fixtures and preserved declared writes.');
} finally {
  if (server.listening) await new Promise((resolve) => server.close(resolve));
  await rm(fixture, { recursive: true, force: true });
}

async function run(task, command, options = [], stdin = 'ignore') {
  const child = spawn(resolve(binary), [
    'exec', ...options, task, '--', '/bin/sh', '-c', command,
  ], {
    env: {
      ...process.env,
      GH_TOKEN: 'fixture token',
      AWS_ACCESS_KEY_ID: 'fixture key',
      SSH_AUTH_SOCK: join(fixture, 'private/credential'),
    },
    stdio: [stdin, 'inherit', 'inherit'],
  });
  let timeout;
  return new Promise((resolve, reject) => {
    child.once('error', reject);
    child.once('exit', resolve);
    if (child.stdin) {
      timeout = setTimeout(() => {
        child.kill('SIGTERM');
        reject(new Error('agentbox exec timed out with stdin open'));
      }, OPEN_STDIN_TIMEOUT_MS);
    }
  }).finally(() => {
    clearTimeout(timeout);
    child.stdin?.destroy();
  });
}

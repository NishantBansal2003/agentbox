// Run with node tests/gondolin-clean.mjs <agentbox>. This file doubles as
// the SDK so the bridge can be interrupted deterministically during startup.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

export class RealFSProvider {}
export class ReadonlyProvider {}
export const loadGuestAssets = () => ({});
export const createHttpHooks = () => ({});
export const VM = {
  create({ sandbox, startTimeoutMs }) {
    const disk = sandbox.imagePath.rootfsPath;
    const interrupt = !disk && existsSync(join(sandbox.imagePath, 'interrupt'));
    if (interrupt) process.emit('SIGINT');
    const log = event => appendFileSync(disk, event + '\n');
    return {
      start() {
        log('start ' + startTimeoutMs);
        if (disk.endsWith('/interrupt.ext4')) process.emit('SIGINT');
      },
      async exec(argv) {
        if (interrupt) process.stdout.write('unexpected exec');
        if (!disk) throw new Error('VM disconnected');
        log(argv.at(-1));
        return { ok: true, stdoutBuffer: Buffer.alloc(0), json: () => ({ exit: 0 }) };
      },
      async close() { if (disk) log('close'); },
    };
  },
};

if (process.argv[1] === import.meta.filename) {
  const task = mkdtempSync(join(tmpdir(), 'agentbox-logout-'));
  try {
    const state = join(task, '.agentbox-gondolin');
    mkdirSync(state, { mode: 0o700 });
    mkdirSync(join(task, 'image'));
    writeFileSync(join(task, 'PROMPT.md'), '');
    writeFileSync(join(task, 'run.toml'), `agent="claude"\n[gondolin]\nsdk="${import.meta.filename}"\nimage="image"`);
    const env = { HOME: task, PATH: process.env.PATH };
    const exec = spawnSync(process.argv[2], ['exec', task, '--', 'true'], { env });
    assert.equal(exec.status, 1);
    assert.equal(exec.stdout.length, 0);
    assert.equal(exec.stderr.toString(), 'Gondolin execution failed: VM disconnected\n');
    mkdirSync(join(task, 'image', 'interrupt'));
    const interrupted = spawnSync(process.argv[2], ['exec', task, '--', 'true'], { env });
    assert.equal(interrupted.status, 130);
    assert.equal(interrupted.stdout.toString(), '');
    assert.equal(interrupted.stderr.toString(), '');
    for (const name of ['interrupt', 'unconfirmed']) {
      const disk = join(state, name + '.ext4');
      writeFileSync(disk, '');
      const result = spawnSync(process.argv[2], ['clean', '-y', task], { env });
      assert.equal(result.status, 1, result.stderr.toString());
      assert.equal(readFileSync(disk, 'utf8'), name === 'interrupt'
        ? 'start 30000\nclose\n' : 'start 30000\nclaude\nclose\n');
      rmSync(disk);
    }
  } finally {
    rmSync(task, { recursive: true, force: true });
  }
}

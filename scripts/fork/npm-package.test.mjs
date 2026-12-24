import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

test("the npm package leaves out the fork's own folders", () => {
  const listed = execFileSync('npm', ['pack', '--dry-run', '--ignore-scripts', '--json'], {
    cwd: fileURLToPath(new URL('../..', import.meta.url)),
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
    shell: process.platform === 'win32',
    stdio: ['ignore', 'pipe', 'ignore'],
  });
  const paths = JSON.parse(listed)[0].files.map((file) => file.path);
  assert.ok(paths.includes('package.json'));
  assert.deepEqual(
    paths.filter((path) => /^scripts\/(fork|harness)\//.test(path)),
    []
  );
});

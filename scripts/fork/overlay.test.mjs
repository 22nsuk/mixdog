// @test-input ../../src/rules/
// @test-input ../../src/agents/
// @test-input ../../src/orchestration/
// @test-input ../../src/workflows/
// @test-input ./overlay/
// @test-input ./overlay-base.json
import assert from 'node:assert/strict';
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmdirSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join } from 'node:path';
import test from 'node:test';

import { tempDirFor } from '../lib/scoped-temp.mjs';
import { accept, apply, DEFAULT_PATHS, drift, main, otherRules, plan, RECORD } from './overlay.mjs';

const put = (root, files) => {
  for (const [path, content] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), content);
  }
};
const read = (...path) => readFileSync(join(...path), 'utf8');
const states = (units) => Object.fromEntries(units.map(({ unit, state }) => [unit, state]));

function rig(t) {
  const root = tempDirFor(t, 'fork-overlay');
  const paths = { overlay: join(root, 'overlay'), base: join(root, 'base.json'), shipped: join(root, 'src') };
  put(paths.shipped, {
    'rules/lead/LEAD.md': 'upstream lead',
    'rules/shared/05-old.md': 'upstream shared rule',
  });
  put(paths.overlay, {
    'rules/lead/LEAD.md': 'my lead',
    'agents/mine/AGENT.md': 'my agent',
    'agents/mine/agent.json': '{}',
  });
  accept(paths);
  const data = join(root, 'data');
  mkdirSync(data);
  return { paths, data };
}

test('every shipped file under the overlay is the one the overlay was last compared with', () => {
  assert.deepEqual(
    drift(),
    [],
    'compare these with scripts/fork/overlay, then run `node scripts/fork/overlay.mjs accept`'
  );
});

test('a shared rule of the overlay is its text alone: the app takes the condition from the shipped file', () => {
  const dir = join(DEFAULT_PATHS.overlay, 'rules/shared');
  for (const name of readdirSync(dir)) assert.doesNotMatch(read(dir, name), /^---/, name);
});

test('an upstream change, removal or addition under the overlay is reported until it is accepted', (t) => {
  const { paths } = rig(t);
  assert.deepEqual(drift(paths), []);
  put(paths.shipped, { 'rules/lead/LEAD.md': 'upstream lead 2', 'agents/mine/AGENT.md': 'upstream has one too' });
  assert.deepEqual(
    drift(paths).map(({ path, why }) => `${path} ${why}`),
    ['agents/mine/AGENT.md was added upstream', 'rules/lead/LEAD.md changed upstream']
  );
  accept(paths);
  assert.deepEqual(drift(paths), []);
  put(paths.shipped, { 'rules/lead/LEAD.md': 'my lead' });
  accept(paths);
  assert.deepEqual(drift(paths), [{ path: 'rules/lead/LEAD.md', why: 'equals the shipped file' }]);
});

test('install writes the overlay and follows later changes', (t) => {
  const { paths, data } = rig(t);
  assert.deepEqual(states(plan(data, paths)), { 'agents/mine': 'write', 'rules/lead/LEAD.md': 'write' });
  apply(data, { paths });
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead');
  assert.equal(read(data, 'agents/mine/AGENT.md'), 'my agent');
  assert.deepEqual(states(plan(data, paths)), { 'agents/mine': 'same', 'rules/lead/LEAD.md': 'same' });

  put(paths.overlay, { 'rules/lead/LEAD.md': 'my lead 2' });
  assert.deepEqual(states(plan(data, paths)), { 'agents/mine': 'same', 'rules/lead/LEAD.md': 'write' });
  apply(data, { paths });
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead 2');
});

test('a different overlay must switch explicitly before any writes, removals or adoption', (t) => {
  const { paths, data } = rig(t);
  apply(data, { paths });
  const original = read(data, RECORD);
  const next = { ...paths, overlay: join(data, '../another') };
  put(next.overlay, { 'rules/lead/LEAD.md': 'other lead', 'rules/new.md': 'new' });
  const run = (...args) => main([...args, '--data-dir', data], { paths: next, log() {} });
  for (const command of ['status', 'install', 'uninstall']) {
    assert.equal(run(command), 1);
    assert.equal(run(command, '--replace'), 1);
    assert.equal(read(data, RECORD), original);
    assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead');
    assert.equal(existsSync(join(data, 'rules/new.md')), false);
    assert.equal(existsSync(join(data, 'backups')), false);
  }

  assert.equal(run('install', '--switch-source'), 0);
  const [dir] = readdirSync(join(data, 'backups'));
  assert.equal(read(data, 'backups', dir, RECORD), original);
  assert.equal(read(data, 'backups', dir, 'rules/lead/LEAD.md'), 'my lead');
  assert.equal(read(data, 'backups', dir, 'agents/mine/AGENT.md'), 'my agent');
  assert.equal(existsSync(join(data, 'agents/mine')), false);
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'other lead');
  assert.equal(run('status'), 0);
  assert.equal(apply(data, { paths }).blocked, true);
  assert.equal(read(data, 'rules/new.md'), 'new');
});

test('a protected last unit still guards the entire installation before a source switch', (t) => {
  for (const state of ['deleted', 'archived', 'edited']) {
    const { data, paths } = rig(t);
    const agent = 'agents/mine/AGENT.md';
    apply(data, { paths, files: new Map([[agent, 'original']]) });
    if (state === 'deleted') rmSync(join(data, 'agents'), { recursive: true });
    if (state === 'archived') put(data, { 'agents/mine/.deleted': '' });
    if (state === 'edited') put(data, { [agent]: 'user edit' });
    const next = { ...paths, overlay: join(data, '../new') };
    put(next.overlay, { [agent]: 'replacement', 'rules/new.md': 'new', 'rules/adopt.md': 'present' });
    put(data, { 'rules/adopt.md': 'present' });
    const record = read(data, RECORD);
    const run = (command) => main([command, '--data-dir', data], { paths: next, log() {} });
    for (const command of ['status', 'install', 'uninstall']) {
      assert.equal(run(command), 1, state);
      assert.equal(read(data, RECORD), record);
      assert.equal(existsSync(join(data, 'rules/new.md')), false);
      assert.equal(existsSync(join(data, 'backups')), false);
    }
    const { backup } = apply(data, { paths: next, switchSource: true });
    assert.equal(read(backup, RECORD), record);
    assert.equal(read(data, 'rules/new.md'), 'new');
    assert.equal(states(plan(data, next))['agents/mine'], state);
    assert.equal(apply(data, { paths: next }).backup, null);
    put(next.overlay, { 'rules/new.md': 'updated' });
    apply(data, { paths: next });
    assert.equal(read(data, 'rules/new.md'), 'updated');
  }
});

test('a new source cannot hide a partial deletion or edit by matching it', (t) => {
  const body = 'agents/mine/AGENT.md';
  const settings = 'agents/mine/agent.json';
  for (const deleted of [true, false]) {
    const { paths, data } = rig(t);
    apply(data, { paths });
    if (deleted) rmSync(join(data, settings));
    else put(data, { [body]: 'my revision' });

    const next = { ...paths, overlay: join(data, '../next') };
    put(next.overlay, { [body]: 'my revision' });
    if (!deleted) put(next.overlay, { [settings]: '{"updated":true}' });
    const install = (...flags) => main(['install', '--data-dir', data, ...flags], { paths: next, log() {} });
    assert.equal(install('--switch-source'), 1);
    assert.equal(read(data, body), deleted ? 'my agent' : 'my revision');
    assert.equal(existsSync(join(data, settings)), !deleted);
    if (!deleted) assert.equal(read(data, settings), '{}');

    // Even an exact match with the incoming folder cannot erase evidence of a local edit.
    put(next.overlay, { [settings]: '{}' });
    assert.equal(install(), 1);
    assert.equal(install('--replace'), 1);
    assert.equal(existsSync(join(data, settings)), !deleted);
    assert.equal(install('--switch-source', '--replace'), 0);
    assert.equal(read(data, body), 'my revision');
    assert.equal(read(data, settings), '{}');
    assert.equal(install(), 0);
  }
});

test('a deleted rule survives a round trip through an overlay without that path until restored', (t) => {
  const { data, paths } = rig(t);
  const rule = 'rules/lead/LEAD.md';
  apply(data, { paths });
  rmSync(join(data, rule));
  const next = { ...paths, overlay: join(data, '../new') };
  put(next.overlay, { 'rules/other.md': 'other' });
  apply(data, { paths: next, switchSource: true });
  apply(data, { paths, switchSource: true });
  assert.equal(existsSync(join(data, rule)), false);
  assert.equal(states(plan(data, paths))[rule], 'deleted');
  apply(data, { paths, restore: [rule] });
  assert.equal(read(data, rule), 'my lead');
  rmSync(join(data, rule));
  main(['uninstall', '--data-dir', data], { paths, log() {} });
  assert.equal(existsSync(join(data, RECORD)), false);
});

test('a legacy hash cannot authorize another source or override edits and deletions', (t) => {
  const { paths, data } = rig(t);
  apply(data, { paths });
  const legacy = Object.fromEntries(
    Object.entries(JSON.parse(read(data, RECORD))).map(([path, entry]) => [path, entry.hash ?? entry])
  );
  put(data, { [RECORD]: JSON.stringify(legacy) });
  put(paths.overlay, { 'rules/lead/LEAD.md': 'next' });
  assert.equal(apply(data, { paths, replace: true }).blocked, true);
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead');
  put(data, { 'agents/mine/AGENT.md': 'my edit' });
  const { backup } = apply(data, { paths, switchSource: true });
  assert.equal(read(backup, 'rules/lead/LEAD.md'), 'my lead');
  assert.equal(read(data, 'agents/mine/AGENT.md'), 'my edit');
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'next');
  rmSync(join(data, 'agents/mine'), { recursive: true });
  assert.equal(apply(data, { paths, switchSource: true, replace: true }).backup, null);
  assert.equal(existsSync(join(data, 'agents/mine')), false);
  assert.equal(apply(data, { paths, restore: ['agents/mine'] }).blocked, true);
});

test('a persistent label distinguishes branches in place and follows a relocated overlay', (t) => {
  const { paths, data } = rig(t);
  put(dirname(paths.overlay), { 'overlay-source': 'first' });
  apply(data, { paths });
  const moved = { ...paths, overlay: join(data, '../moved/overlay') };
  put(dirname(moved.overlay), { 'overlay-source': 'first\n' });
  put(moved.overlay, { 'rules/lead/LEAD.md': 'relocated' });
  assert.equal(apply(data, { paths: moved }).backup, null);
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'relocated');
  put(dirname(moved.overlay), { 'overlay-source': 'second' });
  assert.equal(apply(data, { paths: moved, files: new Map() }).blocked, true);
  const { backup } = apply(data, { paths: moved, files: new Map(), switchSource: true });
  assert.equal(read(backup, 'rules/lead/LEAD.md'), 'relocated');
  assert.equal(existsSync(join(data, RECORD)), false);
});

test('a failed source backup leaves the old overlay and its record intact', (t) => {
  const { paths, data } = rig(t);
  apply(data, { paths });
  const record = read(data, RECORD);
  put(data, { backups: 'not a directory' });
  const next = { ...paths, overlay: join(data, '../new') };
  put(next.overlay, { 'rules/lead/LEAD.md': 'new lead' });
  assert.throws(() => apply(data, { paths: next, switchSource: true }));
  assert.equal(read(data, RECORD), record);
  assert.equal(read(data, 'agents/mine/AGENT.md'), 'my agent');
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead');
});

test('a folder with an edited file is left whole; --replace backs it up first', (t) => {
  const { paths, data } = rig(t);
  put(data, { 'agents/mine/AGENT.md': 'edited in the app' });
  assert.equal(main(['install', '--data-dir', data], { log() {}, paths }), 1);
  assert.equal(read(data, 'agents/mine/AGENT.md'), 'edited in the app');
  assert.equal(existsSync(join(data, 'agents/mine/agent.json')), false);
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead');

  const { backup } = apply(data, { paths, replace: true });
  assert.equal(read(data, 'agents/mine/AGENT.md'), 'my agent');
  assert.equal(read(backup, 'agents/mine/AGENT.md'), 'edited in the app');
});

test('what the user deleted for good stays deleted until it is restored by name', (t) => {
  const { paths, data } = rig(t);
  apply(data, { paths });
  // What the app leaves of an agent of the user's own once it is deleted for good, and of a rule set back to the shipped one.
  rmSync(join(data, 'agents'), { recursive: true });
  rmSync(join(data, 'rules/lead/LEAD.md'));
  put(paths.overlay, { 'agents/mine/AGENT.md': 'my agent 2', 'rules/lead/LEAD.md': 'my lead 2' });
  for (const replace of [false, true, false]) {
    const { units } = apply(data, { paths, replace });
    assert.deepEqual(states(units), { 'agents/mine': 'deleted', 'rules/lead/LEAD.md': 'deleted' });
  }
  assert.equal(existsSync(join(data, 'agents')), false);

  const run = (...args) => main(['install', '--data-dir', data, ...args], { log() {}, paths });
  assert.equal(run('--restore', 'agents/typo'), 2);
  assert.equal(run('--restore', 'agents/mine'), 0);
  assert.equal(read(data, 'agents/mine/AGENT.md'), 'my agent 2');
  assert.deepEqual(states(plan(data, paths)), { 'agents/mine': 'same', 'rules/lead/LEAD.md': 'deleted' });
});

test('a folder that lost one of its installed files counts as edited', (t) => {
  const { paths, data } = rig(t);
  apply(data, { paths });
  rmSync(join(data, 'agents/mine/agent.json'));
  assert.equal(states(apply(data, { paths }).units)['agents/mine'], 'edited');
  assert.equal(existsSync(join(data, 'agents/mine/agent.json')), false);
});

test('files already there with the same content count as installed, so uninstall deletes them', (t) => {
  const { paths, data } = rig(t);
  put(data, { 'rules/lead/LEAD.md': 'my lead' });
  assert.equal(states(plan(data, paths))['rules/lead/LEAD.md'], 'adopt');
  main(['uninstall', '--data-dir', data], { log() {}, paths });
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead', 'not before an install');
  apply(data, { paths });
  assert.equal(states(plan(data, paths))['rules/lead/LEAD.md'], 'same');
  main(['uninstall', '--data-dir', data], { log() {}, paths });
  assert.equal(existsSync(join(data, 'rules')), false);
});

test('only a rule that a shipped file has too is listed as hiding one', (t) => {
  const { paths, data } = rig(t);
  put(data, {
    'rules/lead/LEAD.md': 'the overlay has it',
    'rules/lead/PERSONA.md': 'nothing shipped by that name',
    'rules/shared/user-mine.md': 'a rule of the user',
    'rules/shared/05-old.md': 'an old copy',
  });
  assert.deepEqual(otherRules(data, paths), ['rules/shared/05-old.md']);
});

test('an agent archived in the app is not brought back', (t) => {
  const { paths, data } = rig(t);
  put(data, { 'agents/mine/.deleted': '' });
  apply(data, { paths });
  assert.deepEqual(readdirSync(join(data, 'agents/mine')), ['.deleted']);
});

test('uninstall takes out what install wrote and keeps edits and other files', (t) => {
  const { paths, data } = rig(t);
  put(data, { 'rules/shared/05-old.md': 'an old copy' });
  apply(data, { paths });
  put(data, { 'rules/lead/LEAD.md': 'edited later' });

  main(['uninstall', '--data-dir', data], { log() {}, paths });
  assert.equal(existsSync(join(data, 'agents')), false);
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'edited later');
  assert.equal(read(data, 'rules/shared/05-old.md'), 'an old copy');
  assert.deepEqual(Object.keys(JSON.parse(read(data, RECORD))), ['rules/lead/LEAD.md']);
});

// `junction` needs no privilege on Windows and is an ordinary link elsewhere.
const link = (target, path) => symlinkSync(target, path, 'junction');

test('uninstall through linked folders empties them and leaves the links', (t) => {
  const { paths, data } = rig(t);
  const kept = join(data, '../kept');
  for (const dir of ['rules/lead', 'agents/mine']) {
    mkdirSync(join(kept, dir), { recursive: true });
    mkdirSync(dirname(join(data, dir)), { recursive: true });
  }
  rmdirSync(join(data, 'rules'));
  link(join(kept, 'rules'), join(data, 'rules'));
  link(join(kept, 'agents/mine'), join(data, 'agents/mine'));
  apply(data, { paths });
  assert.equal(read(kept, 'rules/lead/LEAD.md'), 'my lead');

  apply(data, { paths, files: new Map() });
  for (const path of ['rules', 'agents/mine']) assert.ok(lstatSync(join(data, path)).isSymbolicLink(), path);
  assert.deepEqual(readdirSync(join(kept, 'rules')), []);
  assert.deepEqual(readdirSync(join(kept, 'agents/mine')), []);
  assert.equal(existsSync(join(data, RECORD)), false);
});

test('--replace backs up what a linked folder holds, not the link', (t) => {
  const { paths, data } = rig(t);
  const kept = join(data, '../kept');
  put(kept, { 'AGENT.md': 'edited elsewhere' });
  mkdirSync(join(data, 'agents'));
  link(kept, join(data, 'agents/mine'));
  const { backup } = apply(data, { paths, replace: true });
  assert.equal(read(kept, 'AGENT.md'), 'my agent');
  assert.equal(read(backup, 'agents/mine/AGENT.md'), 'edited elsewhere');
});

test('a rule in a linked folder is listed like any other', (t) => {
  const { paths, data } = rig(t);
  const kept = join(data, '../kept');
  put(kept, { '05-old.md': 'an old copy' });
  mkdirSync(join(data, 'rules'));
  link(kept, join(data, 'rules/shared'));
  assert.deepEqual(otherRules(data, paths), ['rules/shared/05-old.md']);
});

test('a file dropped from the overlay is removed by the next install', (t) => {
  const { paths, data } = rig(t);
  apply(data, { paths });
  const files = new Map([['rules/lead/LEAD.md', 'my lead']]);
  assert.equal(states(plan(data, paths, files))['agents/mine'], 'remove');
  apply(data, { paths, files });
  assert.equal(existsSync(join(data, 'agents')), false);
  assert.equal(read(data, 'rules/lead/LEAD.md'), 'my lead');
});

test('a missing data directory is an error, not a new one', (t) => {
  const { paths, data } = rig(t);
  const absent = join(data, 'typo');
  assert.equal(main(['install', '--data-dir', absent], { log() {}, paths }), 1);
  assert.equal(existsSync(absent), false);
});

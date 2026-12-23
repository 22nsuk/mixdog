#!/usr/bin/env node
// This fork's own prompt text, kept apart from the shipped files so an upstream sync cannot conflict with it. See README.md.
// Usage: node scripts/fork/overlay.mjs <check|accept|status|install|uninstall> [options]
import { createHash } from 'node:crypto';
import {
  cpSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
export const DEFAULT_PATHS = {
  overlay: join(HERE, 'overlay'),
  base: join(HERE, 'overlay-base.json'),
  shipped: resolve(HERE, '../../src'),
};
/** What `install` wrote, by path under the data directory: how a later run tells its own files from the user's edits. */
export const RECORD = 'fork-overlay.json';

const text = (file) => readFileSync(file, 'utf8').replaceAll('\r\n', '\n');
const hash = (value) => createHash('sha256').update(value).digest('hex');
const hashOf = (file) => (existsSync(file) ? hash(text(file)) : null);
const readJson = (file, fallback) => (existsSync(file) ? JSON.parse(readFileSync(file, 'utf8')) : fallback);

function walk(root, prefix = '') {
  if (!existsSync(root)) return [];
  return readdirSync(root, { withFileTypes: true })
    .flatMap((entry) => {
      const path = prefix + entry.name;
      return entry.isDirectory() ? walk(join(root, entry.name), `${path}/`) : [path];
    })
    .sort();
}

/** The shipped file an overlay file stands in for, under `src/`. */
const shippedPath = (path) => (path.startsWith('skills/') ? `defaults/${path}` : path);
/** Files that only make sense together: an agent, workflow or skill folder. A rule or an orchestration mode is one file. */
const unitOf = (path) => (/^(?:agents|workflows|skills)\//.test(path) ? path.split('/').slice(0, 2).join('/') : path);

/** Overlay files whose shipped counterpart is not the one the overlay was last compared with, or that no longer add anything. */
export function drift(paths = DEFAULT_PATHS) {
  const base = readJson(paths.base, {});
  const files = walk(paths.overlay);
  const found = [];
  for (const path of files) {
    const shipped = hashOf(join(paths.shipped, shippedPath(path)));
    if (!(path in base)) found.push({ path, why: 'has no recorded upstream version' });
    else if (shipped !== base[path]) {
      const why =
        shipped === null ? 'was removed upstream' : base[path] === null ? 'was added upstream' : 'changed upstream';
      found.push({ path, why });
    } else if (shipped === hashOf(join(paths.overlay, path))) found.push({ path, why: 'equals the shipped file' });
  }
  for (const path of Object.keys(base))
    if (!files.includes(path)) found.push({ path, why: 'is recorded but not in the overlay' });
  return found;
}

/** Records the shipped files as they are now as what the overlay was compared with. */
export function accept(paths = DEFAULT_PATHS) {
  const base = Object.fromEntries(
    walk(paths.overlay).map((path) => [path, hashOf(join(paths.shipped, shippedPath(path)))])
  );
  writeFileSync(paths.base, `${JSON.stringify(base, null, 2)}\n`);
}

/** What the data directory should hold: the overlay, and the shipped rest of each skill it changes (a user skill replaces the whole folder). */
function wanted(paths) {
  const files = new Map();
  for (const path of walk(paths.overlay)) {
    if (path.startsWith('skills/')) {
      const unit = unitOf(path);
      const root = join(paths.shipped, shippedPath(unit));
      for (const rest of walk(root)) {
        const file = `${unit}/${rest}`;
        if (!files.has(file) && !rest.endsWith('.test.mjs')) files.set(file, text(join(root, rest)));
      }
    }
    files.set(path, text(join(paths.overlay, path)));
  }
  return files;
}

/**
 * Compares the data directory with the overlay, one unit at a time. `state` is `same`, `write` (missing, or as this script left
 * it), `edited` (holds something this script did not write), `archived` (an agent the user deleted) or `remove` (no longer in the overlay).
 */
export function plan(dataDir, paths = DEFAULT_PATHS, files = wanted(paths)) {
  const recorded = readJson(join(dataDir, RECORD), {});
  const units = new Map();
  for (const path of new Set([...files.keys(), ...Object.keys(recorded)])) {
    const unit = unitOf(path);
    units.set(unit, [...(units.get(unit) ?? []), path]);
  }
  return [...units].map(([unit, members]) => {
    const now = new Map(members.map((path) => [path, hashOf(join(dataDir, path))]));
    const goal = (path) => (files.has(path) ? hash(files.get(path)) : null);
    let state = 'write';
    if (existsSync(join(dataDir, unit, '.deleted'))) state = 'archived';
    else if (members.every((path) => now.get(path) === goal(path))) state = 'same';
    else if (members.some((path) => ![null, goal(path), recorded[path]].includes(now.get(path)))) state = 'edited';
    else if (members.every((path) => !files.has(path))) state = 'remove';
    return { unit, state, members };
  });
}

/** Rule files the overlay does not own. The app reads them before the shipped ones, so an old one hides every later change. */
export function otherRules(dataDir, paths = DEFAULT_PATHS) {
  const own = new Set(walk(paths.overlay));
  return walk(join(dataDir, 'rules'), 'rules/').filter(
    (path) => path.endsWith('.md') && !own.has(path) && !path.startsWith('rules/shared/user-')
  );
}

function writeFile(file, content) {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(`${file}.tmp`, content);
  renameSync(`${file}.tmp`, file);
}

function removeEmpty(dir, stop) {
  for (let at = dir; at !== stop && existsSync(at) && readdirSync(at).length === 0; at = dirname(at)) rmdirSync(at);
}

/** Brings the data directory in line with `files`. What the user edited stays unless `replace`, and is then backed up first. */
export function apply(
  dataDir,
  { paths = DEFAULT_PATHS, files = wanted(paths), replace = false, now = new Date() } = {}
) {
  const recordFile = join(dataDir, RECORD);
  const recorded = readJson(recordFile, {});
  const units = plan(dataDir, paths, files);
  const backup = join(dataDir, 'backups', `fork-overlay-${now.toISOString().replace(/[:.]/g, '-')}`);
  for (const { unit, state, members } of units) {
    if (state === 'archived' || (state === 'edited' && !replace)) continue;
    if (state === 'edited') cpSync(join(dataDir, unit), join(backup, unit), { recursive: true });
    for (const path of members) {
      const file = join(dataDir, path);
      if (files.has(path)) {
        if (state !== 'same') writeFile(file, files.get(path));
        recorded[path] = hash(files.get(path));
      } else {
        rmSync(file, { force: true });
        removeEmpty(dirname(file), dataDir);
        delete recorded[path];
      }
    }
  }
  if (Object.keys(recorded).length) writeFile(recordFile, `${JSON.stringify(recorded, null, 2)}\n`);
  else rmSync(recordFile, { force: true });
  return { units, backup: existsSync(backup) ? backup : null };
}

const USAGE = `node scripts/fork/overlay.mjs <command> [--data-dir <dir>] [--replace]

  check       fail when a shipped file under the overlay changed since it was last compared
  accept      record the shipped files as compared (after carrying over what matters)
  status      show how the data directory differs from the overlay; changes nothing
  install     write the overlay to the data directory; files you edited are kept
  uninstall   take the installed files out again; files you edited are kept

  --data-dir  default: MIXDOG_DATA_DIR, else <MIXDOG_HOME or ~/.mixdog>/data
  --replace   overwrite edited files too, after a copy to <data dir>/backups`;

const WORDS = {
  same: 'up to date',
  write: 'to write',
  edited: 'edited, kept',
  archived: 'archived in the app, skipped',
  remove: 'to remove',
};

export function main(argv, { env = process.env, log = console.log, paths = DEFAULT_PATHS } = {}) {
  const [command, ...rest] = argv;
  let dataDir = env.MIXDOG_DATA_DIR || join(env.MIXDOG_HOME || join(homedir(), '.mixdog'), 'data');
  let replace = false;
  for (let i = 0; i < rest.length; i++) {
    if (rest[i] === '--replace') replace = true;
    else if (rest[i] === '--data-dir' && rest[i + 1]) dataDir = resolve(rest[++i]);
    else {
      log(USAGE);
      return 2;
    }
  }
  if (command === 'check') {
    const found = drift(paths);
    for (const { path, why } of found) log(`${shippedPath(path)} ${why}`);
    log(
      found.length
        ? 'Compare each with the overlay, then run `accept`.'
        : 'The overlay matches the shipped files it was compared with.'
    );
    return found.length ? 1 : 0;
  }
  if (command === 'accept') {
    accept(paths);
    return 0;
  }
  if (!['status', 'install', 'uninstall'].includes(command)) {
    log(USAGE);
    return 2;
  }

  // A mistyped folder must not quietly become a new data directory.
  if (!existsSync(dataDir)) {
    log(`No data directory at ${dataDir}. Start the app once, or pass --data-dir.`);
    return 1;
  }
  const files = command === 'uninstall' ? new Map() : wanted(paths);
  const { units, backup } =
    command === 'status' ? { units: plan(dataDir, paths, files) } : apply(dataDir, { paths, files, replace });
  const done = command !== 'status';
  log(dataDir);
  for (const { unit, state } of units) {
    const word = !done
      ? WORDS[state]
      : { write: 'written', remove: 'removed', edited: replace ? 'replaced' : WORDS.edited }[state];
    log(`  ${unit}: ${word ?? WORDS[state]}`);
  }
  if (backup) log(`Edited files were copied to ${backup}`);
  for (const path of otherRules(dataDir, paths)) log(`  ${path}: not from the overlay, and hides the shipped rule`);
  if (done) log('Restart the app to use the change.');
  return units.some(({ state }) => state === 'edited') && !replace ? 1 : 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href)
  process.exitCode = main(process.argv.slice(2));

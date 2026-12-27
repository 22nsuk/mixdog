#!/usr/bin/env node
// This fork's own prompt text, kept apart from the shipped files so an upstream sync cannot conflict with it. See README.md.
// Usage: node scripts/fork/overlay.mjs <check|accept|status|install|uninstall> [options]
import { createHash } from 'node:crypto';
import {
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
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

/** Files that only make sense together: an agent or workflow folder. A rule or an orchestration mode is one file. */
const unitOf = (path) => (/^(?:agents|workflows)\//.test(path) ? path.split('/').slice(0, 2).join('/') : path);

/** Overlay files whose shipped counterpart is not the one the overlay was last compared with, or that no longer add anything. */
export function drift(paths = DEFAULT_PATHS) {
  const base = readJson(paths.base, {});
  const files = walk(paths.overlay);
  const found = [];
  for (const path of files) {
    const shipped = hashOf(join(paths.shipped, path));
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
  const base = Object.fromEntries(walk(paths.overlay).map((path) => [path, hashOf(join(paths.shipped, path))]));
  writeFileSync(paths.base, `${JSON.stringify(base, null, 2)}\n`);
}

// Separate worktrees are separate sources by default. A checkout shared by
// multiple overlays can give each a persistent label beside the overlay.
function sourceId(paths) {
  const label = join(dirname(paths.overlay), 'overlay-source');
  if (!existsSync(label)) return hash(`directory:${resolve(paths.overlay)}`);
  const value = text(label).trim();
  if (!value) throw Error('Empty overlay-source label');
  return hash(`label:${value}`);
}

/** What the data directory should hold. */
const wanted = (paths) => new Map(walk(paths.overlay).map((path) => [path, text(join(paths.overlay, path))]));

/**
 * Compares the data directory with the overlay, one unit at a time. `state` is one of:
 * - `same`; `adopt`: the same, but not recorded as installed yet
 * - `write`: never installed, or as the last install left it
 * - `edited`: holds, or lacks, something other than the last install wrote
 * - `deleted`: installed before and gone since, such as an agent deleted for good, which leaves no other trace
 * - `archived`: an agent deleted once in the app
 * - `remove`: no longer in the overlay
 */
export function plan(dataDir, paths = DEFAULT_PATHS, files = wanted(paths), options = {}) {
  return compare(dataDir, files, readJson(join(dataDir, RECORD), {}), sourceId(paths), options);
}

function compare(dataDir, files, recorded, source, { replace = false, restore = [], uninstall = false }) {
  const units = new Map();
  for (const path of new Set([...files.keys(), ...Object.keys(recorded)])) {
    const unit = unitOf(path);
    units.set(unit, [...(units.get(unit) ?? []), path]);
  }
  return [...units].map(([unit, members]) => {
    const now = new Map(members.map((path) => [path, hashOf(join(dataDir, path))]));
    const goal = (path) => (files.has(path) ? hash(files.get(path)) : null);
    const installed = members.filter((path) => path in recorded);
    // An incoming file can match a local edit, and an omitted path can match
    // a local deletion. Only the previous install can vouch for a tracked file.
    const untouched = (path) => {
      const current = now.get(path);
      if (path in recorded) return current === (recorded[path].hash ?? recorded[path]);
      return current === null || current === goal(path);
    };
    let state = 'write';
    if (existsSync(join(dataDir, unit, '.deleted'))) state = 'archived';
    else if (installed.length && members.every((path) => now.get(path) === null))
      state = uninstall ? 'remove' : 'deleted';
    else if (!members.every(untouched)) state = 'edited';
    else if (members.every((path) => now.get(path) === goal(path))) state = installed.length ? 'same' : 'adopt';
    else if (members.every((path) => !files.has(path))) state = 'remove';
    const keep =
      state === 'archived' || (state === 'edited' && !replace) || (state === 'deleted' && !restore.includes(unit));
    // Even a skipped unit identifies the installation. Keeping it across a switch
    // never grants the new source permission to replace its content later.
    const sourceChanged = installed.some((path) => {
      const entry = recorded[path];
      return (entry.keptBy ?? entry.source) !== source || (!keep && entry.source !== source);
    });
    return { unit, state, members, sourceChanged, keep };
  });
}

/** The user's versions of shipped rules that the overlay does not own. The app reads them first, so an old one hides every later change. */
export function otherRules(dataDir, paths = DEFAULT_PATHS) {
  return walk(join(paths.shipped, 'rules'), 'rules/').filter(
    (path) => existsSync(join(dataDir, path)) && !existsSync(join(paths.overlay, path))
  );
}

function writeFile(file, content) {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(`${file}.tmp`, content);
  renameSync(`${file}.tmp`, file);
}

/** Removes `dir` and the folders above it as long as they are empty, up to `stop` or a link: a linked folder is the user's own. */
function removeEmpty(dir, stop) {
  for (let at = dir; at !== stop; at = dirname(at)) {
    const found = lstatSync(at, { throwIfNoEntry: false });
    if (!found || found.isSymbolicLink() || readdirSync(at).length) return;
    rmdirSync(at);
  }
}

/**
 * Brings the data directory in line with `files`. What the user edited stays unless `replace`, and is then backed up first. What
 * the user deleted stays away unless `restore` names it.
 */
export function apply(
  dataDir,
  {
    paths = DEFAULT_PATHS,
    files = wanted(paths),
    replace = false,
    restore = [],
    switchSource = false,
    uninstall = false,
    now = new Date(),
  } = {}
) {
  const recordFile = join(dataDir, RECORD);
  const recorded = readJson(recordFile, {});
  const source = sourceId(paths);
  const units = compare(dataDir, files, recorded, source, { replace, restore, uninstall });
  const switching = units.some(({ sourceChanged }) => sourceChanged);
  if (switching && !switchSource) return { units, blocked: true, backup: null };

  const changes = units.filter(({ keep }) => !keep);
  // Finish every backup before the first write, including units dropped by the new source.
  let backup = null;
  if (switching || changes.some(({ state }) => state === 'edited')) {
    const root = join(dataDir, 'backups');
    mkdirSync(root, { recursive: true });
    backup = mkdtempSync(join(root, `fork-overlay-${now.toISOString().replace(/[:.]/g, '-')}-`));
    if (switching) cpSync(recordFile, join(backup, RECORD));
    for (const { unit, state } of changes) {
      if ((switching || state === 'edited') && existsSync(join(dataDir, unit)))
        cpSync(join(dataDir, unit), join(backup, unit), { recursive: true, dereference: true });
    }
  }

  if (switching) {
    for (const { keep, members } of units) {
      if (!keep) continue;
      for (const path of members) {
        const entry = recorded[path];
        if (entry) recorded[path] = { hash: entry.hash ?? entry, source: entry.source, keptBy: source };
      }
    }
  }
  for (const { state, members } of changes) {
    for (const path of members) {
      const file = join(dataDir, path);
      if (files.has(path)) {
        if (state !== 'same' && state !== 'adopt') writeFile(file, files.get(path));
        recorded[path] = { hash: hash(files.get(path)), source };
      } else {
        rmSync(file, { force: true });
        removeEmpty(dirname(file), dataDir);
        delete recorded[path];
      }
    }
  }
  if (Object.keys(recorded).length) writeFile(recordFile, `${JSON.stringify(recorded, null, 2)}\n`);
  else rmSync(recordFile, { force: true });
  return { units, backup };
}

const USAGE = `node scripts/fork/overlay.mjs <command> [--data-dir <dir>] [--switch-source] [--replace] [--restore <name>]...

  check       fail when a shipped file under the overlay changed since it was last compared
  accept      record the shipped files as compared (after carrying over what matters)
  status      show how the data directory differs from the overlay; changes nothing
  install     write the overlay to the data directory; what you edited or deleted is left as it is.
              Files already there with the same content count as installed from then on
  uninstall   delete the installed files; files you edited are kept

  --data-dir  default: MIXDOG_DATA_DIR, else <MIXDOG_HOME or ~/.mixdog>/data
  --switch-source  back up and switch a different or unknown installation source
  --replace   overwrite edited files too, after a copy to <data dir>/backups
  --restore   install again what you deleted, by the name status shows, such as agents/senior-worker-2`;

const WORDS = {
  same: 'up to date',
  adopt: 'already there',
  write: 'to write',
  edited: 'edited, kept',
  deleted: 'deleted since it was installed, skipped',
  archived: 'archived in the app, skipped',
  remove: 'to remove',
};

export function main(argv, { env = process.env, log = console.log, paths = DEFAULT_PATHS } = {}) {
  const [command, ...rest] = argv;
  let dataDir = env.MIXDOG_DATA_DIR || join(env.MIXDOG_HOME || join(homedir(), '.mixdog'), 'data');
  let replace = false;
  let switchSource = false;
  const restore = [];
  for (let i = 0; i < rest.length; i++) {
    if (rest[i] === '--replace') replace = true;
    else if (rest[i] === '--switch-source' && ['install', 'uninstall'].includes(command)) switchSource = true;
    else if (rest[i] === '--restore' && rest[i + 1]) restore.push(rest[++i]);
    else if (rest[i] === '--data-dir' && rest[i + 1]) dataDir = resolve(rest[++i]);
    else {
      log(USAGE);
      return 2;
    }
  }
  if (command === 'check') {
    const found = drift(paths);
    for (const { path, why } of found) log(`${path} ${why}`);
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
  const unknown = restore.filter((name) => ![...files.keys()].some((path) => unitOf(path) === name));
  if (unknown.length) {
    log(`Not in the overlay: ${unknown.join(', ')}`);
    return 2;
  }
  const { units, backup, blocked } =
    command === 'status'
      ? { units: plan(dataDir, paths, files, { replace, restore }) }
      : apply(dataDir, { paths, files, replace, restore, switchSource, uninstall: command === 'uninstall' });
  const done = command !== 'status' && !blocked;
  log(dataDir);
  for (const { unit, state, sourceChanged } of units) {
    const did = { write: 'written', remove: 'removed', adopt: 'already there, counts as installed from now on' };
    if (replace) did.edited = 'replaced';
    if (restore.includes(unit)) did.deleted = 'restored';
    const warning = sourceChanged && !done ? ' (different or unknown source)' : '';
    log(`  ${unit}: ${(done && did[state]) || WORDS[state]}${warning}`);
  }
  if (backup) log(`Backup: ${backup}`);
  for (const path of otherRules(dataDir, paths)) log(`  ${path}: not from the overlay, and hides the shipped rule`);
  if (!done && units.some(({ sourceChanged }) => sourceChanged)) {
    log('No changes made. Check the overlay source before using --switch-source.');
    return 1;
  }
  if (done) log('Restart the app to use the change.');
  return units.some(({ state }) => state === 'edited') && !replace ? 1 : 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href)
  process.exitCode = main(process.argv.slice(2));

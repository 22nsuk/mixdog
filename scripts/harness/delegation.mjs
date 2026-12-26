// Read only the recorded inline messages. Neither model text nor user-defined identifiers enter a report.
import { createReadStream, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const workers = new Set(['worker', 'advanced-worker-2', 'senior-worker-2', 'heavy-worker', 'front-worker']);
const clean = (value) => (typeof value === 'string' ? value.trim() : '');

// Match mixdog-agent's scope::normalize_agent_name for the roles reported here.
function roleOf(name) {
  const id = clean(name)
    .toLowerCase()
    .replace(/[\s_]+/g, '-');
  if (id === 'review') return 'reviewer';
  if (id === 'heavy' || id === 'heavyworker') return 'heavy-worker';
  return workers.has(id) || id === 'reviewer' || id === 'advisor' ? id : 'other';
}

function counters() {
  return {
    runs: 0,
    completed: 0,
    interrupted: 0,
    elapsedMs: 0,
    uncachedInput: 0,
    cachedRead: 0,
    output: 0,
    tools: 0,
    edits: 0,
    shellWriteHints: 0,
    cancelledTests: 0,
    laterTests: 0,
    spawn: 0,
    send: 0,
  };
}

function request() {
  return {
    runs: 0,
    elapsedMs: 0,
    uncachedInput: 0,
    cachedRead: 0,
    output: 0,
    tools: 0,
    edits: 0,
    shellWriteHints: 0,
    workerCalls: 0,
    reviews: 0,
    reviewerFollowups: 0,
    advice: 0,
    other: 0,
    firstWorkerCall: null,
    editsBeforeWorker: null,
    editsBeforeReview: null,
    writesAwaitingAdvice: 0,
    shellHintsAwaitingAdvice: 0,
  };
}

export function sample() {
  return {
    sessions: 0,
    unavailable: 0,
    outsideRequestRuns: 0,
    unmatchedCalls: 0,
    untrackedAdvice: 0,
    failedDelegations: 0,
    roles: {},
    requests: [],
  };
}

// These can include a test fixture, a dry run, or a quoted command. Never count them as edits.
const writeHint =
  /\b(?:writeFile(?:Sync)?|write_text|write_bytes|writeAll\w*|set-content|add-content|out-file|copy-item|move-item|remove-item|appendFile(?:Sync)?|git apply)\b|\bopen\([^,\n]{1,180},\s*['"][wax]/i;
const testHint =
  /\b(?:playwright\s+test|(?:npm|pnpm|cargo|node)\s+(?:run\s+)?(?:--)?test\b|pytest|unittest|nextest)\b/i;

// mixdog-tools accepts legacy type and infers spawn for an agent with a brief.
function agentAction(args) {
  if (args.action != null || args.type != null) return args.action ?? args.type;
  if (clean(args.agent) && [args.prompt, args.message, args.file].some(clean)) return 'spawn';
}

function dispatch(report, row, tags, waiting, args, result) {
  const action = agentAction(args);
  const namedTag = clean(args.tag);
  // Cleanup reports counts, not the tags removed. A normal close can also say "not closed".
  if (
    (action === 'close' || action === 'cancel') &&
    result.toolKind === 'normal' &&
    /^agent close: ok(?:\r?\n|$)/.test(result.content)
  ) {
    tags.delete(namedTag);
  }
  if (action !== 'spawn' && action !== 'send') return;
  if (result.toolKind !== 'normal') {
    if (row) report.failedDelegations++;
    return;
  }
  // A spawn may omit either the tag (auto-assigned) or the role (same-tag reuse).
  // Read only the tool's acknowledgement, never a worker report after the blank line.
  const ack = typeof result.content === 'string' ? result.content.split(/\r?\n\r?\n/, 1)[0] : '';
  const queued = ack.startsWith('agent message queued');
  const target = queued || ack.startsWith('agent task: ') ? /^target: (\S+)/m.exec(ack)?.[1] : undefined;
  const tag = namedTag || (target !== '-' ? target : undefined);
  const agent = (queued && /^agent: (.+)$/m.exec(ack)?.[1]) || (action === 'spawn' && clean(args.agent));
  const role = agent ? roleOf(agent) : (tags.get(tag) ?? 'other');
  if (agent && tag) tags.set(tag, role);
  if (role === 'advisor') {
    const id = /^agent task: (\S+)/.exec(ack)?.[1];
    if (id) waiting.add(id);
    else if (row) report.untrackedAdvice++;
  }
  if (!row) return;
  report.roles[role] ??= counters();
  report.roles[role][action]++;
  if (workers.has(role)) row.workerCalls++;
  else if (role === 'reviewer') {
    row.reviews++;
    if (action === 'send') row.reviewerFollowups++;
  } else if (role === 'advisor') row.advice++;
  else row.other++;
  return role;
}

// First dispatch positions depend on call order, even when parallel results arrive in reverse.
function measurePositions(calls) {
  for (const { row, edit, role } of calls) {
    row.tools++;
    if (edit) row.edits++;
    if (workers.has(role)) {
      row.firstWorkerCall ??= row.tools;
      row.editsBeforeWorker ??= row.edits;
    } else if (role === 'reviewer') row.editsBeforeReview ??= row.edits;
  }
}

export function measureSession(report, events, since, before) {
  const tags = new Map(),
    waiting = new Set(),
    tests = new Set(),
    pending = new Map(),
    requestCalls = [];
  const header = events[0].header.inline;
  const lead = header.agent === 'lead';
  if (!lead && !header.parentSessionId) return;
  // User items (including execution notifications) can precede their run's start record.
  const starts = new Map();
  for (const e of events) {
    if (e.k === 'run' && e.phase === 'started' && e.at >= since && e.at < before) starts.set(e.rid, e.at);
  }
  if (!starts.size) return;
  report.sessions++;
  const role = lead ? 'lead' : roleOf(header.agent);
  report.roles[role] ??= counters();
  const stats = report.roles[role];
  let totals = header;
  let active;
  let row;
  let cancelled = false;
  for (const e of events) {
    if (e.k === 'run') {
      if (e.phase === 'started') {
        active = starts.has(e.rid) ? e.rid : undefined;
        if (!active) continue;
        stats.runs++;
        if (lead) {
          if (row) row.runs++;
          else report.outsideRequestRuns++;
        }
      } else if (active === e.rid && ['completed', 'failed', 'interrupted'].includes(e.phase)) {
        if (e.phase === 'completed') stats.completed++;
        if (e.phase === 'interrupted') stats.interrupted++;
        const elapsed = Math.max(0, e.at - starts.get(e.rid));
        stats.elapsedMs += elapsed;
        if (row) row.elapsedMs += elapsed;
        active = undefined;
      }
    }
    if (e.k === 'meta') {
      const m = e.change?.inline?.set;
      if (m?.totalInputTokens === undefined) continue;
      if (active) {
        for (const [key, field] of [
          ['uncachedInput', 'totalUncachedInputTokens'],
          ['cachedRead', 'totalCachedReadTokens'],
          ['output', 'totalOutputTokens'],
        ]) {
          const delta = Math.max(0, (m[field] ?? 0) - (totals[field] ?? 0));
          stats[key] += delta;
          if (row) row[key] += delta;
        }
      }
      totals = m;
    }
    if (e.k !== 'item' || e.form !== 'message') continue;
    const b = e.body.inline;
    const selected = starts.has(e.turn);
    if (e.role === 'user') {
      const transcript = b.meta?.transcript;
      const queuedPrompt = transcript?.fromQueue === true && transcript.typed === true && e.turn !== active;
      if (lead && (e.op?.method === 'turn/start' || queuedPrompt)) {
        row = selected ? request() : null;
        if (row) report.requests.push(row);
        cancelled = false;
      }
      // A wake batch includes the first execution again in its list of completion spans.
      const batch = transcript?.completions;
      for (const x of Array.isArray(batch) && batch.length ? batch : [b.meta?.execution]) {
        if (!x || !['completed', 'cancelled', 'failed'].includes(x.status)) continue;
        const id = x.executionId ?? x.id;
        if (x.surface === 'agent') waiting.delete(id);
        if (x.surface === 'shell' && tests.delete(id) && x.status === 'cancelled') {
          if (selected) stats.cancelledTests++;
          cancelled = true;
        }
      }
    }
    if (e.role === 'assistant') {
      for (const call of b.toolCalls ?? []) {
        const entry = { call, selected, row: selected ? row : null };
        pending.set(call.id, entry);
        if (entry.row) requestCalls.push(entry);
        if (selected) stats.tools++;
        if (call.name === 'shell' && testHint.test(call.arguments?.command)) {
          entry.test = true;
          if (cancelled && selected) stats.laterTests++;
          cancelled = false;
        }
      }
    }
    // Replay task state across the whole session. Only charge the originating call's window.
    if (e.role !== 'tool') continue;
    const entry = pending.get(b.toolCallId);
    if (!entry) continue;
    pending.delete(b.toolCallId);
    const { call, row: current } = entry;
    if (lead && call.name === 'agent') {
      entry.role = dispatch(report, current, tags, waiting, call.arguments ?? {}, b);
    }
    if (entry.test && b.toolMeta?.executionId) tests.add(b.toolMeta.executionId);
    if (!entry.selected) continue;
    entry.edit = ['edit', 'write', 'apply_patch'].includes(call.name) && b.toolKind === 'normal';
    if (entry.edit) {
      stats.edits++;
      if (current && waiting.size) current.writesAwaitingAdvice++;
    } else if (call.name === 'shell' && writeHint.test(call.arguments?.command)) {
      stats.shellWriteHints++;
      if (current) {
        current.shellWriteHints++;
        if (waiting.size) current.shellHintsAwaitingAdvice++;
      }
    }
  }
  for (const entry of pending.values()) if (entry.selected) report.unmatchedCalls++;
  measurePositions(requestCalls);
}

export function summarize({ requests, ...sample }, includeRows = false) {
  const count = (fn) => requests.filter(fn).length;
  const implementationRuns = Object.entries(sample.roles).reduce(
    (n, [role, r]) => n + (workers.has(role) ? r.completed : 0),
    0
  );
  return {
    ...sample,
    implementationRuns,
    requests: requests.length,
    withWorker: count((r) => r.workerCalls),
    reviewOnly: count((r) => r.reviews && !r.workerCalls && !r.advice && !r.other),
    withAdvisor: count((r) => r.advice),
    repeatedReview: count((r) => r.reviews > 1),
    reviewerReuse: count((r) => r.reviewerFollowups > 0),
    tenEdits: count((r) => r.edits >= 10),
    tenEditsWithoutWorker: count((r) => r.edits >= 10 && !r.workerCalls),
    ...(includeRows ? { rows: requests } : {}),
  };
}

// Current session log frame: sequence, byte count, two checksums, then a UTF-8 JSON record.
// Check framing and sequence. This is a sample reader, not the store's recovery or checksum verifier.
function logParts(dir) {
  return readdirSync(dir, { withFileTypes: true })
    .filter((f) => f.isFile() && /^log\.\d{6}$/.test(f.name))
    .map((f) => f.name)
    .sort();
}

async function readSession(dir, since, before) {
  const parts = logParts(dir);
  const events = [];
  let next,
    previous = -1;
  for (const part of parts) {
    const number = Number(part.slice(4));
    const separate = number !== previous + 1;
    if (separate && (previous < 0 || number !== previous + 2)) throw Error('Missing log');
    previous = number;
    const path = join(dir, part);
    const size = statSync(path).size;
    let remaining = 0,
      groupEnd = 0,
      bytes = 0;
    const lines = createInterface({ input: createReadStream(path), crlfDelay: Infinity });
    for await (const line of lines) {
      const payload = line.slice(44);
      if (
        !/^[\da-f]{16} (?:[\da-f]{8} ){3}/.test(line) ||
        Number.parseInt(line.slice(17, 25), 16) !== Buffer.byteLength(payload)
      )
        throw Error('Frame');
      const ordinal = Number.parseInt(line.slice(0, 16), 16);
      const head = separate && bytes === 0;
      bytes += Buffer.byteLength(line) + 1;
      if (head || payload.startsWith('#')) {
        // Inline markers share their first member's ordinal. A large group follows a file
        // number gap and carries a checkpoint with its own ordinal (mixdog-store frame_batch).
        const marker = /^#(group|gfile) ([a-f0-9]{8}) ([a-f0-9]{16}) [a-f0-9]{64}(?: (.+))?$/.exec(payload);
        if (remaining || !marker || ordinal !== next || head !== (marker[1] === 'gfile')) throw Error('Bad group');
        remaining = Number.parseInt(marker[2], 16);
        groupEnd = bytes + Number.parseInt(marker[3], 16);
        if (remaining < 2 || groupEnd > size) throw Error('Incomplete group');
        if (head) {
          if (groupEnd !== size || JSON.parse(marker[4]).k !== 'checkpoint') throw Error('Bad group file');
          next++;
        } else if (marker[4]) throw Error('Bad marker');
        continue;
      }
      const event = JSON.parse(payload);
      if (!events.length) next = event.base?.end_ordinal_exclusive ?? 0;
      if (!Number.isSafeInteger(next) || ordinal !== next) throw Error('Ordinal');
      next++;
      if (remaining && --remaining === 0 && bytes !== groupEnd) throw Error('Group size');
      events.push(event);
    }
    if (!size || remaining || bytes !== size || statSync(path).size !== size) throw Error('Incomplete log');
  }
  if (logParts(dir).join() !== parts.join()) throw Error('Rotated log');
  if (!events.length || !events.some((e) => e.k === 'run' && e.phase === 'started' && e.at >= since && e.at < before))
    return [];
  if (events[0].k !== 'session' || !events[0].header?.inline) throw Error('Missing header');
  if (events.some((e) => e.k === 'item' && e.form === 'message' && !e.body?.inline)) throw Error('External message');
  return events;
}

export async function measureLogs(root, since, before, strict = false) {
  const report = sample();
  for (const d of readdirSync(root, { withFileTypes: true })) {
    if (!d.isDirectory()) continue;
    let events;
    try {
      events = await readSession(join(root, d.name), since, before);
    } catch {
      if (strict) throw Error('Session unreadable, incomplete or changed during sampling');
      report.unavailable++;
      continue;
    }
    if (!events.length) continue;
    measureSession(report, events, since, before);
  }
  return report;
}

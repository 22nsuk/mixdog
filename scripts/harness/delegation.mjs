// Read only the recorded inline messages. Neither model text nor user-defined identifiers enter a report.
import { createReadStream, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const workers = new Set(['worker', 'advanced-worker-2', 'senior-worker-2', 'heavy-worker', 'front-worker']);
function roleOf(id) {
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

function dispatch(report, row, tags, waiting, args, result) {
  const { action, tag, agent } = args;
  if (action === 'close' && result.toolKind === 'normal') tags.delete(tag);
  if (action === 'cleanup' && result.toolKind === 'normal') tags.clear();
  if (action !== 'spawn' && action !== 'send') return;
  if (result.toolKind !== 'normal') {
    if (row) report.failedDelegations++;
    return;
  }
  const role = roleOf(action === 'spawn' ? agent : tags.get(tag));
  if (action === 'spawn' && tag) tags.set(tag, role);
  if (!row) return;
  report.roles[role] ??= counters();
  report.roles[role][action]++;
  if (workers.has(role)) {
    row.workerCalls++;
    row.firstWorkerCall ??= row.tools;
    row.editsBeforeWorker ??= row.edits;
  } else if (role === 'reviewer') {
    row.reviews++;
    if (action === 'send') row.reviewerFollowups++;
    row.editsBeforeReview ??= row.edits;
  } else if (role === 'advisor') {
    row.advice++;
    const id = /^agent task: (\S+)/.exec(result.content)?.[1];
    if (id) waiting.add(id);
    else report.untrackedAdvice++;
  } else row.other++;
}

// A run can be an automatic continuation. A new turn/start user item alone opens a request.
// Keep tag mappings across requests, including those before the window. Resolve tools in dispatch
// order, even if parallel results are logged in reverse order.
export function measureSession(report, events, since, before) {
  const tags = new Map(),
    waiting = new Set(),
    tests = new Set(),
    starts = new Map(),
    results = new Map();
  const header = events[0].header.inline;
  const lead = header.agent === 'lead';
  if (!lead && !header.parentSessionId) return;
  report.sessions++;
  const role = lead ? 'lead' : roleOf(header.agent);
  let totals = header;
  let active = false;
  let row;
  let cancelled = false;
  for (const e of events) {
    if (e.k === 'run' && e.phase === 'started') starts.set(e.rid, e.at);
    if (e.k === 'item' && e.form === 'message' && e.role === 'tool') {
      const b = e.body.inline;
      results.set(b.toolCallId, b);
    }
  }
  const inside = (t) => t >= since && t < before;
  for (const e of events) {
    if (e.k === 'run') {
      if (e.phase === 'started') {
        active = inside(e.at);
        if (!active) continue;
        report.roles[role] ??= counters();
        report.roles[role].runs++;
        if (lead) {
          if (row) row.runs++;
          else report.outsideRequestRuns++;
        }
      } else if (inside(starts.get(e.rid))) {
        const stats = report.roles[role];
        if (e.phase === 'completed') stats.completed++;
        if (e.phase === 'interrupted') stats.interrupted++;
        const elapsed = Math.max(0, e.at - starts.get(e.rid));
        stats.elapsedMs += elapsed;
        if (row) row.elapsedMs += elapsed;
        active = false;
      }
    }
    if (e.k === 'meta') {
      const m = e.change?.inline?.set;
      if (m?.totalInputTokens === undefined) continue;
      if (active) {
        const stats = report.roles[role];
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
    if (e.role === 'user') {
      if (lead && e.op?.method === 'turn/start') {
        row = inside(starts.get(e.turn)) ? request() : null;
        if (row) report.requests.push(row);
        cancelled = false;
      }
      const x = b.meta?.execution;
      if (x?.surface === 'agent' && ['completed', 'cancelled', 'failed'].includes(x.status)) waiting.delete(x.id);
      if (x?.surface === 'shell' && x.status === 'cancelled' && tests.delete(x.id) && active) {
        report.roles[role].cancelledTests++;
        cancelled = true;
      }
    }
    if (e.role !== 'assistant') continue;
    const selected = inside(starts.get(e.turn));
    for (const c of b.toolCalls ?? []) {
      const args = c.arguments ?? {},
        result = results.get(c.id);
      const current = selected ? row : null;
      const stats = report.roles[role];
      if (selected) {
        stats.tools++;
        if (current) current.tools++;
        if (!result) report.unmatchedCalls++;
      }
      if (!result) continue;
      if (lead && c.name === 'agent') dispatch(report, current, tags, waiting, args, result);
      if (!selected) continue;
      if (c.name === 'shell' && testHint.test(args.command)) {
        if (cancelled) {
          stats.laterTests++;
          cancelled = false;
        }
        if (result.toolMeta?.executionId) tests.add(result.toolMeta.executionId);
      }
      const edit = ['edit', 'write', 'apply_patch'].includes(c.name) && result.toolKind === 'normal';
      const hint = c.name === 'shell' && writeHint.test(args.command);
      if (!edit && !hint) continue;
      const key = edit ? 'edits' : 'shellWriteHints';
      stats[key]++;
      if (current) {
        current[key]++;
        if (waiting.size) current[edit ? 'writesAwaitingAdvice' : 'shellHintsAwaitingAdvice']++;
      }
    }
  }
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
async function readSession(dir, since, before) {
  const parts = readdirSync(dir, { withFileTypes: true })
    .filter((f) => f.isFile() && /^log\.\d{6}$/.test(f.name))
    .map((f) => f.name)
    .sort();
  const events = [];
  for (const part of parts) {
    const path = join(dir, part);
    const size = statSync(path).size;
    let remaining = 0,
      bytes = 0;
    const lines = createInterface({ input: createReadStream(path), crlfDelay: Infinity });
    for await (const line of lines) {
      if (
        !/^[\da-f]{16} (?:[\da-f]{8} ){3}/.test(line) ||
        Number.parseInt(line.slice(0, 16), 16) !== events.length ||
        Number.parseInt(line.slice(17, 25), 16) !== Buffer.byteLength(line.slice(44))
      )
        throw Error('Frame');
      bytes += Buffer.byteLength(line) + 1;
      // A group marker shares its first member's ordinal. Reject a torn group as a unit.
      const payload = line.slice(44);
      if (payload.startsWith('#group ')) {
        if (remaining || !/^#group [a-f0-9]{8} /.test(payload)) throw Error('Bad group');
        remaining = Number.parseInt(payload.slice(7, 15), 16);
        continue;
      }
      if (remaining) remaining--;
      events.push(JSON.parse(payload));
    }
    if (remaining || bytes !== size || statSync(path).size !== size) throw Error('Growing log');
  }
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

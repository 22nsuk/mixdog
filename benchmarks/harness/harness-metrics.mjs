// Local aggregate only. No prompts, arguments, paths, session IDs or tool output leave this process.
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { parseArgs } from 'node:util';
import { attachCore } from '../../scripts/rust-core/lib/core-session.mjs';

const { values } = parseArgs({ options: {
  runtime: { type: 'string', default: join(tmpdir(), 'mixdog') },
  limit: { type: 'string', default: '10' },
  since: { type: 'string' },
} });
const limit = Number(values.limit);
const since = values.since ? Date.parse(values.since) : 0;
if (!Number.isSafeInteger(limit) || limit < 1 || limit > 100 || !Number.isFinite(since)) {
  throw Error('Use --limit 1..100 and optional --since ISO date (new threads only)');
}

const known = new Set('read grep find glob code_graph list shell apply_patch edit agent explore todo task Skill load_tool web_search web_fetch'.split(' '));
const nameOf = name => known.has(name) ? name : 'other';
const counts = { immediateRereads: 0, unchangedAfterError: 0 };
const tokens = {};
function add(table, key, amount = 1) {
  table[key] = (table[key] ?? 0) + amount;
}

function measure(messages) {
  const pending = new Map();
  let previous, lastEdit;
  for (const m of messages) {
    if (m.role === 'user') previous = lastEdit = undefined;
    if (m.role === 'assistant') {
      for (const call of m.toolCalls ?? []) {
        const name = nameOf(call.name);
        add(counts, 'calls.' + name);
        const signature = JSON.stringify([call.name, call.arguments]);
        const path = call.arguments?.file_path;
        if (name === 'read' && lastEdit && [path].flat().includes(lastEdit)) add(counts, 'immediateRereads');
        if (previous?.failed && previous.signature === signature) add(counts, 'unchangedAfterError');
        previous = lastEdit = undefined;
        pending.set(call.id, { name, signature, path });
      }
    }
    if (m.role !== 'tool') continue;
    const call = pending.get(m.toolCallId);
    if (!call) { add(counts, 'unmatchedResults'); continue; }
    pending.delete(m.toolCallId);
    const failed = m.toolKind === 'error';
    if (failed) add(counts, 'errors.' + call.name);
    if (m.toolKind === 'skipped') add(counts, 'skipped');
    lastEdit = undefined;
    if (call.name === 'edit' && typeof call.path === 'string' && m.toolKind === 'normal') {
      add(counts, 'successfulPathEdits');
      lastEdit = call.path;
    }
    previous = { signature: call.signature, failed };
  }
  add(counts, 'unmatchedCalls', pending.size);
}

const core = await attachCore({ runtimeRoot: values.runtime, timeoutMs: 60000, clientName: 'harness-metrics', mainWindowId: 'harness-metrics' });
async function call(method, params) {
  const response = await core.call(method, params);
  return response.result ?? response;
}
try {
  const { data } = await call('thread/list', { limit: 100 });
  const sample = data.filter(t => !t.working && !t.agentWorking && !t.leadWorking && t.status?.type !== 'active'
    && (!since || (Number(t.createdAt) || Date.parse(t.createdAt)) >= since)).slice(0, limit);
  for (const t of sample) {
    const threadId = t.id;
    const { inspection, usage } = await call('thread/contextStatus', { threadId, options: { inspect: true } });
    for (const item of inspection.entries) {
      if (item.category === 'system') add(tokens, 'system', item.tokens);
      if (item.kind === 'tool') add(tokens, 'schema.' + nameOf(item.label), item.tokens);
      if (item.kind === 'overhead') add(tokens, 'framing', item.tokens);
    }
    for (const key of ['totalInputTokens', 'totalCachedReadTokens', 'totalOutputTokens']) {
      if (Number.isFinite(usage?.[key])) add(tokens, key, usage[key]);
    }
    add(counts, 'compactions', t.compactCount ?? 0);
    const page = await call('thread/modelMessages/list', { threadId, start: 0, limit: 100 });
    add(counts, 'messagesSampled', page.messages.length);
    add(counts, 'messagesOutsideSample', page.messageCount - page.messages.length);
    measure(page.messages);
  }
  console.log(JSON.stringify({ capturedAt: new Date().toISOString(), since: values.since, sessions: sample.length,
    scope: 'First 100 model messages per sampled idle thread. Context estimates and reported usage cover the thread snapshot.',
    counts, tokens }, null, 2));
} finally {
  await core.close();
}

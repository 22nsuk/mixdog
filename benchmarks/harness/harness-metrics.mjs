// Local aggregate only. No prompts, arguments, paths, session IDs or tool output leave this process.
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { parseArgs } from 'node:util';
import { idleThreads, qualitySample, readQualityPage, toolBucket } from '../../apps/desktop/src/shared/usage-quality.ts';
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

const metrics = qualitySample();
const tokens = {};
function add(table, key, amount = 1) {
  table[key] = (table[key] ?? 0) + amount;
}
const core = await attachCore({ runtimeRoot: values.runtime, timeoutMs: 60000, clientName: 'harness-metrics', mainWindowId: 'harness-metrics' });
async function call(method, params) {
  const response = await core.call(method, params);
  return response.result ?? response;
}
try {
  const sample = idleThreads(await call('thread/list', { limit: 100 }), limit, since);
  for (const t of sample) {
    const threadId = t.id;
    const { inspection, usage } = await call('thread/contextStatus', { threadId, options: { inspect: true } });
    for (const item of inspection.entries) {
      if (item.category === 'system') add(tokens, 'system', item.tokens);
      if (item.kind === 'tool') add(tokens, 'schema.' + toolBucket(item.label), item.tokens);
      if (item.kind === 'overhead') add(tokens, 'framing', item.tokens);
    }
    for (const key of ['totalInputTokens', 'totalCachedReadTokens', 'totalOutputTokens']) {
      if (Number.isFinite(usage?.[key])) add(tokens, key, usage[key]);
    }
    await readQualityPage(call, t, metrics);
  }
  console.log(JSON.stringify({ capturedAt: new Date().toISOString(), since: values.since, ...metrics,
    scope: 'First 100 model messages per sampled idle thread. Context estimates and reported usage cover the thread snapshot.',
    tokens }, null, 2));
} finally {
  await core.close();
}

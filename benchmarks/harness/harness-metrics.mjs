// Local aggregate only. No prompts, arguments, paths, session IDs or tool output leave this process.
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { parseArgs } from 'node:util';
import {
  idleThreads,
  measurePage,
  qualitySample,
  readQualityPage,
  toolBucket,
} from '../../apps/desktop/src/shared/usage-quality.ts';
import { measureRecovery, recoverySample } from './recovery.mjs';
import { attachCore } from '../../scripts/rust-core/lib/core-session.mjs';

const { values } = parseArgs({
  options: {
    runtime: { type: 'string', default: join(tmpdir(), 'mixdog') },
    limit: { type: 'string', default: '10' },
    since: { type: 'string' },
    before: { type: 'string' },
    position: { type: 'string', default: 'first' },
  },
});
const limit = Number(values.limit);
const { position } = values;
const cutoff = (date, fallback) =>
  date === undefined ? fallback : Date.parse(/^\d{4}-\d{2}-\d{2}$/.test(date) ? `${date}T00:00:00` : date);
const since = cutoff(values.since, 0);
const before = cutoff(values.before, Infinity);
if (
  !Number.isSafeInteger(limit) ||
  limit < 1 ||
  limit > 100 ||
  !Number.isFinite(since) ||
  !(before > since) ||
  !['first', 'latest'].includes(position)
) {
  throw Error(
    'Use --limit 1..100 with --position first|latest and optional ISO creation dates --since (inclusive) and --before (exclusive)'
  );
}

const metrics = qualitySample();
const recovery = recoverySample();
const tokens = {};
function add(table, key, amount = 1) {
  table[key] = (table[key] ?? 0) + amount;
}
const core = await attachCore({
  runtimeRoot: values.runtime,
  timeoutMs: 60000,
  clientName: 'harness-metrics',
  mainWindowId: 'harness-metrics',
});
async function call(method, params) {
  const response = await core.call(method, params);
  return response.result ?? response;
}
try {
  const sample = idleThreads(await call('thread/list', { limit: 100 }), limit, since, before);
  for (const t of sample) {
    const threadId = t.id;
    const page = await readQualityPage(call, t, position);
    measurePage(metrics, page, t.compactCount);
    measureRecovery(recovery, page.messages);
    const { inspection, usage } = await call('thread/contextStatus', { threadId, options: { inspect: true } });
    for (const item of inspection.entries) {
      if (item.category === 'system') add(tokens, 'system', item.tokens);
      if (item.kind === 'tool') add(tokens, 'schema.' + toolBucket(item.label), item.tokens);
      if (item.kind === 'overhead') add(tokens, 'framing', item.tokens);
    }
    for (const key of ['totalInputTokens', 'totalCachedReadTokens', 'totalCacheWriteTokens', 'totalOutputTokens']) {
      if (Number.isFinite(usage?.[key])) add(tokens, key, usage[key]);
    }
  }
  console.log(
    JSON.stringify(
      {
        capturedAt: new Date().toISOString(),
        since: values.since && new Date(since).toISOString(),
        before: values.before && new Date(before).toISOString(),
        position,
        ...metrics,
        scope: `Up to 100 ${position} available model messages per idle thread after compaction. Standalone git/github are in legacy only. Recorded notices count newly saved text. Wire replays and per-notice charges are unknown. Context estimates and reported cache and usage totals cover the thread snapshot.`,
        recovery,
        tokens,
      },
      null,
      2
    )
  );
} finally {
  await core.close();
}

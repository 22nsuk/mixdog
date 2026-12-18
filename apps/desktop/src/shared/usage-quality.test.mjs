import assert from 'node:assert/strict';
import test from 'node:test';
import { idleThreads, measurePage, qualitySample, readUsageQuality } from './usage-quality.ts';

const astra = 'gpt-6.3-astra';
const sol = 'gpt-6.2-sol';
const call = (id, name, args, modelId = astra) => ({
  role: 'assistant',
  meta: { transcript: { modelId } },
  toolCalls: [{ id, name, arguments: args }],
});
const result = (toolCallId, toolKind = 'normal') => ({ role: 'tool', toolCallId, toolKind });
function sample(messages) {
  const out = qualitySample();
  measurePage(out, { messages, messageCount: messages.length + 3 }, 2);
  return out;
}

test('a changed retry needs a known result, and a route change cannot claim a recovery', () => {
  const { counts, byModel } = sample([
    call('a', 'git', { a: 1, b: 2 }),
    result('a', 'error'),
    call('b', 'git', { b: 2, a: 1 }),
    result('b', 'error'),
    call('c', 'git', { a: 3 }),
    result('c'),
    call('d', 'git', {}),
    result('d', 'error'),
    call('e', 'git', { a: 1 }, sol),
    result('e', 'error'),
    call('f', 'git', { a: 2 }, sol),
    result('f', 'skipped'),
    call('g', 'git', {}),
    result('g', 'error'),
    { role: 'user' },
    call('h', 'git', {}),
  ]);
  assert.equal(counts.unchangedAfterError, 1);
  assert.equal(counts.changedAfterError, 2);
  assert.equal(counts.changedRetryCompleted, 1);
  assert.equal(counts.changedRetrySuccess, 1);
  assert.equal(counts.completed, 6);
  assert.equal(byModel[astra]['errors.git'], 4);
  assert.equal(byModel[sol].skipped, 1);
  assert.equal(counts.unmatchedCalls, 1);
  assert.equal(counts.messagesOutsideSample, 3);
  assert.equal(counts.compactions, 2);
});

test('same path after a successful edit, exact repeat after a successful search, no carry across mutations', () => {
  const { counts } = sample([
    call('a', 'edit', { file_path: 'p' }),
    result('a'),
    call('b', 'read', { file_path: ['q', 'p'] }),
    result('b'),
    call('c', 'grep', { pattern: 'x' }),
    result('c'),
    call('d', 'grep', { pattern: 'x' }),
    result('d'),
    call('e', 'edit', { file_path: 'p' }),
    result('e', 'error'),
    call('f', 'read', { file_path: 'p' }),
    result('f'),
    call('g', 'grep', { pattern: 'x' }),
    result('g'),
    { role: 'user' },
    call('h', 'grep', { pattern: 'x' }),
    result('h'),
  ]);
  assert.equal(counts.immediateRereads, 1);
  assert.equal(counts.successfulPathEdits, 1);
  assert.equal(counts.repeatedSearches, 1);
  assert.equal(counts.searches, 4);
});

test('no private model, tool, paths, content, output or identifiers in the aggregate', () => {
  const out = sample([
    call('private-id', 'private-tool', { file_path: 'private-path' }, 'private-model'),
    { ...result('private-id'), content: 'private-output' },
    { role: 'user', content: 'private-text' },
  ]);
  assert.equal(out.byModel.other['calls.other'], 1);
  assert.doesNotMatch(JSON.stringify(out), /private/);
});

test('sample skips active and older threads, handles missing pages and honors cancellation', async () => {
  const data = [
    { working: true },
    { agentWorking: true },
    { leadWorking: true },
    { status: { type: 'active' } },
    ...Array.from({ length: 12 }, (_, n) => ({ id: String(n), createdAt: n })),
  ];
  assert.deepEqual(
    idleThreads({ data }, 1, 10).map((t) => t.id),
    ['10']
  );
  const controller = new AbortController();
  const reads = [];
  const read = async (method, params) => {
    if (method === 'thread/list') return { data };
    reads.push(params.threadId);
    if (params.threadId === '1') throw Error('private details');
    return { messages: [], messageCount: 0 };
  };
  const out = await readUsageQuality(read, controller.signal);
  assert.equal(out.sessions, 9);
  assert.equal(out.unavailable, 1);
  assert.deepEqual(
    reads,
    Array.from({ length: 10 }, (_, n) => String(n))
  );
  await assert.rejects(
    readUsageQuality(async (method, params) => {
      if (params.threadId === '0') controller.abort();
      return read(method, params);
    }, controller.signal),
    { name: 'AbortError' }
  );
  assert.equal(reads.length, 11);
});

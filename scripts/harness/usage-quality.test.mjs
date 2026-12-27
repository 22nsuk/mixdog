import assert from 'node:assert/strict';
import test from 'node:test';
import { idleThreads, measurePage, qualityRates, qualitySample, readQualityPage } from './usage-quality.ts';

const astra = 'gpt-6.3-astra';
const sol = 'gpt-6.2-sol';
const call = (id, name, args, modelId = astra) => ({
  role: 'assistant',
  meta: { transcript: { modelId, provider: 'private' } },
  toolCalls: [{ id, name, arguments: args }],
});
const result = (toolCallId, toolKind = 'normal') => ({ role: 'tool', toolCallId, toolKind });
function sample(messages) {
  const out = qualitySample();
  measurePage(out, { messages, messageCount: messages.length + 3 }, 2);
  return out;
}

test('Opus 5.6 groups prefixed IDs without joining different retry routes', () => {
  const id = 'claude-opus-5-6';
  const r = sample([
    call('a', 'read', {}, 'private/Claude-Opus-5-6'),
    result('a', 'error'),
    call('b', 'read', {}, id),
    result('b', 'error'),
    call('c', 'read', {}, id),
    result('c'),
  ]);
  assert.equal(r.byModel[id].calls, 3);
  assert.equal(r.byModel[id].unchangedAfterError, 1);
  assert.equal(r.counts.calls, 3);
  assert(!JSON.stringify(r).includes('private'));
});

test('bridge targets use the same retry keys, model and legacy groups as direct calls', () => {
  const replay = (wrap) =>
    sample([
      wrap('a', 'grep', { pattern: 'x' }),
      result('a', 'error'),
      call('b', 'grep', { pattern: 'x' }),
      result('b'),
      wrap('c', 'Skill', {}),
      result('c'),
      wrap('d', 'github', {}),
      result('d'),
    ]);
  const direct = replay(call);
  assert.equal(direct.counts.unchangedAfterError, 1);
  assert.equal(direct.counts['calls.Skill'], 1);
  assert.equal(direct.legacy.counts['calls.github'], 1);
  assert.deepEqual(
    replay((id, name, args) => call(id, 'call_tool', { name, arguments: args })),
    direct
  );
});

test('malformed and recursive bridge calls stay outside target metrics', () => {
  const target = { name: 'browser', arguments: { action: 'click' } };
  const invalid = [
    { ...target, extra: true },
    { name: 'browser', arguments: [] },
    { name: 'browser' },
    { name: 'call_tool', arguments: target },
    { name: 'load_tool', arguments: target },
  ];
  const { counts } = sample(invalid.map((args, i) => call(String(i), 'call_tool', args)));
  assert.equal(counts['calls.other'], invalid.length);
});

test('a changed retry needs a known result, and a route change cannot claim a recovery', () => {
  const {
    legacy: { counts, byModel },
    counts: scope,
  } = sample([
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
  assert.equal(counts.changedPairCompleted, 1);
  assert.equal(counts.changedPairNormal, 1);
  assert.equal(counts.completed, 6);
  assert.equal(byModel[astra]['errors.git'], 4);
  assert.equal(byModel[sol].skipped, 1);
  assert.equal(counts.unmatchedCalls, 1);
  assert.equal(scope.calls, undefined);
  assert.equal(scope.messagesOutsideSample, 3);
  assert.equal(scope.compactions, 2);
});

test('repeat searches survive reads but not edits or a new turn', () => {
  const { counts } = sample([
    grep('a', 'x'),
    result('a'),
    call('b', 'read', { file_path: 'p' }),
    result('b'),
    grep('c', 'x'),
    result('c'),
    call('d', 'edit', { file_path: 'p' }),
    result('d', 'error'),
    grep('e', 'x'),
    result('e'),
    { role: 'user' },
    grep('f', 'x'),
    result('f'),
  ]);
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

test('only idle threads created within the cutoffs are sampled, up to the limit', () => {
  const since = Date.parse('2026-12-18T00:00:00+09:00');
  const data = [
    { working: true },
    { agentWorking: true },
    { leadWorking: true },
    { status: { type: 'active' } },
    { id: 'old', createdAt: since - 1 },
    { id: 'undated' },
    { id: 'first', createdAt: '2026-12-17T15:00:00Z' },
    { id: 'last', createdAt: since + 1 },
  ];
  const picked = (...args) => idleThreads({ data }, ...args).map((t) => t.id);
  assert.deepEqual(picked(10), ['old', 'undated', 'first', 'last']);
  assert.deepEqual(picked(1), ['old']);
  assert.deepEqual(picked(10, since), ['first', 'last']);
  assert.deepEqual(picked(10, since, since + 1), ['first']);
});

function batch(...calls) {
  return { ...calls[0], toolCalls: calls.flatMap((m) => m.toolCalls) };
}
const grep = (id, pattern) => call(id, 'grep', { pattern });
const failed = (id) => result(id, 'error');

test('the failed sibling can be anywhere in the batch and results can arrive out of order', () => {
  for (const reverse of [false, true]) {
    const results = [failed('a'), result('b'), result('c')];
    const counts = sample([
      batch(grep('a', 'a'), grep('b', 'b'), grep('c', 'c')),
      ...(reverse ? results.reverse() : results),
      batch(call('x', 'list', {}), grep('r', 'fixed'), call('y', 'read', { file_path: 'q' })),
      result('y'),
      result('r'),
      result('x'),
    ]).counts;
    assert.equal(counts.changedPairNormal, 1);
    assert.equal(counts.changedPairCompleted, 1);
    assert.equal(counts.calls, 6);
  }
});

test('reserve exact retries before assigning a unique correction, with no double counting', () => {
  const counts = sample([
    batch(grep('a', 'a'), grep('b', 'b')),
    failed('a'),
    failed('b'),
    batch(grep('c', 'fixed'), grep('d', 'a')),
    failed('d'),
    result('c'),
    batch(grep('e', 'a'), grep('f', 'a')),
    result('e'),
    result('f'),
  ]).counts;
  assert.equal(counts.unchangedAfterError, 2);
  assert.equal(counts.changedAfterError, 1);
  assert.equal(counts.changedPairNormal, 1);
});

test('many-to-one, one-to-many and replay of a successful sibling are not evidence of a corrected retry', () => {
  const counts = sample([
    batch(grep('a', 'a'), grep('b', 'b')),
    failed('a'),
    failed('b'),
    grep('c', 'c'),
    failed('c'),
    batch(grep('d', 'd'), grep('e', 'e')),
    failed('d'),
    result('e'),
    grep('f', 'e'),
    result('f'),
  ]).counts;
  assert.equal(counts.ambiguousRetries, 4);
  assert.equal(counts.changedAfterError, undefined);
  assert.equal(counts.unchangedAfterError, undefined);
});

test('current tools, retired tools, missing and unlisted models have separate denominators', () => {
  const out = sample([
    call('a', 'shell', { command: 'git status' }, ''),
    failed('a'),
    call('b', 'shell', {}, ''),
    failed('b'),
    call('c', 'shell', {}, 'private-a'),
    failed('c'),
    call('d', 'shell', {}, 'private-b'),
    result('d'),
    call('e', 'github', {}, 'private-b'),
    failed('e'),
    call('f', 'git', {}, sol),
    result('f'),
  ]);
  assert.equal(out.counts.calls, 4);
  assert.equal(out.counts.completed, 4);
  assert.equal(out.counts.errors, 3);
  assert.equal(out.byModel.unknown.calls, 2);
  assert.equal(out.byModel.other.calls, 2);
  assert.equal(out.legacy.counts.calls, 2);
  assert.equal(out.legacy.byModel.other.errors, 1);
  assert.equal(out.legacy.byModel[sol]['calls.git'], 1);
  assert.equal(out.counts.changedAfterError, undefined);
  assert.equal(out.counts.unchangedAfterError, undefined);
  assert.doesNotMatch(JSON.stringify(out), /private|git status/);
});

test('a user, intervening batch, page boundary or unmatched result prevents inferred retries', () => {
  for (const gap of [
    [{ role: 'user' }],
    [call('x', 'read', {}), result('x')],
    [result('missing')],
    [{ role: 'assistant' }],
  ]) {
    const counts = sample([grep('a', 'a'), failed('a'), ...gap, grep('b', 'b'), result('b')]).counts;
    assert.equal(counts.changedAfterError, undefined);
  }
  const out = sample([grep('a', 'a'), failed('a')]);
  measurePage(out, { messages: [grep('b', 'b'), result('b')], messageCount: 2 });
  assert.equal(out.counts.changedAfterError, undefined);
});

test('a page is the first 100 messages, or the last 100 after a count-only probe', async () => {
  for (const [length, position, expected] of [
    [106, 'first', [[0, 100]]],
    [
      106,
      'latest',
      [
        [0, 0],
        [6, 100],
      ],
    ],
    [
      2,
      'latest',
      [
        [0, 0],
        [0, 100],
      ],
    ],
    [0, 'latest', [[0, 0]]],
  ]) {
    const history = Array.from({ length }, (_, n) => ({ role: 'user', n }));
    const reads = [];
    const page = await readQualityPage(
      async (method, { threadId, start, limit }) => {
        assert.deepEqual([method, threadId], ['thread/modelMessages/list', 'a']);
        reads.push([start, limit]);
        return { messages: history.slice(start, start + limit), messageCount: length };
      },
      { id: 'a' },
      position
    );
    assert.deepEqual(reads, expected);
    assert.equal(page.messageCount, length);
    assert.deepEqual(page.messages, position === 'first' ? history.slice(0, 100) : history.slice(-100));
  }
});

test('a context that changed or came back short between the reads fails', async () => {
  for (const [messageCount, messages, error] of [
    [1, [], /Invalid model message page/],
    [2, [grep('x', 'q'), result('x')], /Model context changed/],
  ]) {
    const read = async (_, p) => (p.limit ? { messageCount, messages } : { messageCount: 1, messages: [] });
    await assert.rejects(readQualityPage(read, { id: 'a' }, 'latest'), error);
  }
});

test('rates compare the counts over their own denominators and leave out one without any', () => {
  const { counts } = sample([
    grep('a', 'x'),
    failed('a'),
    grep('b', 'x'),
    result('b'),
    grep('c', 'x'),
    result('c'),
    call('d', 'todo', {}),
    result('d'),
  ]);
  assert.deepEqual(qualityRates(counts), {
    errors: 0.25,
    unchangedRetriesPerError: 1,
    repeatedSearches: 0.3333,
    todoShare: 0.25,
    'errors.grep': 0.3333,
    'errors.todo': 0,
  });
  assert.deepEqual(qualityRates({}), {});
});

test('an incomplete batch cannot imply a retry and mixed edits invalidate search history', () => {
  const { counts } = sample([
    batch(grep('a', 'x'), grep('missing', 'z')),
    failed('a'),
    batch(grep('d', 'x'), call('e', 'edit', { file_path: 'q' })),
    result('d'),
    result('e'),
    grep('f', 'x'),
    result('f'),
  ]);
  assert.equal(counts.unmatchedCalls, 1);
  assert.equal(counts.unchangedAfterError, undefined);
  assert.equal(counts.repeatedSearches, undefined);
});

test('group by known leaf but require the same original provider and model for retries', () => {
  const id = 'private/GPT-6.3-Astra';
  const first = call('a', 'edit', { file_path: 'private-path' }, id);
  for (const [provider, modelId, n] of [
    ['private', id, 1],
    ['else', id, 0],
    [undefined, id, 0],
    ['private', astra, 0],
  ]) {
    const second = call('b', 'edit', { file_path: 'private-path', new_string: 'private-text' }, modelId);
    second.meta.transcript.provider = provider;
    const out = sample([first, failed('a'), second, result('b')]);
    assert.equal(out.byModel[astra].calls, 2);
    assert.equal(out.counts.sameTargetNormal ?? 0, n);
    assert.doesNotMatch(JSON.stringify(out), /private/);
  }
});

test('separate state checks, other operations, changed targets and missing target information from comparable calls', () => {
  const pairs = [
    ['browser', { action: 'click' }, { action: 'snapshot' }, 'stateCheck'],
    ['computer', { action: 'act' }, { action: 'capture' }, 'stateCheck'],
    [
      'computer',
      { action: 'capture', window_id: 'private' },
      { action: 'capture', input: { window_id: 'private', mode: 'ax' } },
      'sameTarget',
    ],
    [
      'browser',
      { action: 'click', input: { tab: 'a', target: { role: 'button', name: 'private' } } },
      { action: 'click', input: { tab: 'a', target: { name: 'private', role: 'button' }, timeoutMs: 100 } },
      'sameTarget',
    ],
    ['browser', { action: 'click' }, { action: 'navigate' }, 'differentAction'],
    ['task', { action: 'wait', task_id: 'private-a' }, { action: 'wait', task_id: 'private-b' }, 'differentTarget'],
    [
      'browser',
      { action: 'click', input: { tab: 'a', ref: 'private' } },
      { action: 'click', input: { tab: 'b', ref: 'private' } },
      'differentTarget',
    ],
    [
      'browser',
      { action: 'click', input: { tab: 'a' } },
      { action: 'click', input: { tab: 'a', timeoutMs: 10 } },
      'unknownTarget',
    ],
    [
      'browser',
      { action: 'click', input: { tab: 'a', ref: 'private' } },
      { action: 'click', input: { tab: 'a', ref: 'private', timeoutMs: 10 } },
      'sameTarget',
    ],
    ['edit', { path: 'private' }, { file_path: 'private', path: 'other' }, 'sameTarget'],
    ['edit', { file_path: 'private' }, { file_path: '', path: 'private' }, 'sameTarget'],
    ['shell', { command: 'echo private' }, { command: 'echo other' }, 'differentTarget'],
  ];
  for (const [name, a, b, relation] of pairs) {
    const out = sample([call('a', name, a), failed('a'), call('b', name, b), result('b')]);
    assert.equal(out.counts[relation], 1);
    assert.equal(out.counts.changedPairNormal, 1);
    assert.equal(out.counts.sameTargetNormal, relation === 'sameTarget' ? 1 : undefined);
    assert.doesNotMatch(JSON.stringify(out), /private/);
  }
});

test('move retries compare both the source and destination', () => {
  const move = { op: 'move', file_path: 'a', to: 'b' };
  for (const [args, relation] of [
    [{ ...move, to: 'c' }, 'differentTarget'],
    [{ ...move, file_path: 'c' }, 'differentTarget'],
    [{ op: 'move', path: 'a', to: 'b' }, 'sameTarget'],
    [{ op: 'move', file_path: 'a' }, 'unknownTarget'],
  ]) {
    const { counts } = sample([call('a', 'edit', move), failed('a'), call('b', 'edit', args), result('b')]);
    assert.equal(counts[relation], 1, JSON.stringify(args));
    assert.equal(counts.sameTargetNormal, relation === 'sameTarget' ? 1 : undefined);
  }
});

test('shell exit facts are distinct from tool responses, and only the header of a result certifies one', () => {
  const args = { command: 'private' };
  const pair = [call('a', 'shell', args), failed('a'), call('b', 'shell', { ...args, timeout_ms: 90 })];
  const exited = (code) => `[exit code: ${code}]\n\nprivate\n[exit code: 7]`;
  for (const [toolMeta, content, key] of [
    [undefined, exited(1), 'shellExitNonzero'],
    [undefined, exited(-1073741510), 'shellExitNonzero'],
    [undefined, exited(0), 'shellExitZero'],
    [undefined, [{ type: 'text', text: exited(0) }], 'shellExitZero'],
    [undefined, `[tool output offloaded: shell → /private (59 KB, 2 lines)]\n\n${exited(3)}`, 'shellExitNonzero'],
    [{ code: 'shell_exit', exitCode: 0 }, 'replaced by a hook', 'shellExitZero'],
    [{ code: 'shell_queued' }, exited(0), 'shellQueued'],
    [{ code: 'shell_background' }, exited(0), 'shellBackground'],
    [{ code: 'shell-report', executionId: 'private' }, exited(0), 'shellBackgroundOrQueued'],
    [undefined, `private\n${exited(0)}`, 'followupUnknownResult'],
    [undefined, [], 'followupUnknownResult'],
    [undefined, undefined, 'followupUnknownResult'],
  ]) {
    const out = sample([...pair, { ...result('b'), toolMeta, content }]);
    assert.equal(out.counts[key], 1);
    assert.equal(out.counts.changedPairNormal, 1);
    assert.equal(out.counts.sameTargetNormal, 1);
    assert.equal(out.counts.errors, 1);
    assert.doesNotMatch(JSON.stringify(out), /private/);
  }
  const other = sample([pair[0], pair[1], call('b', 'shell', { command: 'changed' }), result('b')]);
  assert.equal(other.counts.followupUnknownResult, 1);
  assert.equal(other.counts.sameTargetNormal, undefined);
  assert.equal(sample(pair).counts.followupUnknownResult, 1);
  assert.equal(sample([...pair, result('b', 'skipped')]).counts.changedPairCompleted, undefined);
  assert.equal(sample([...pair, failed('b')]).counts.sameTargetErrors, 1);
});

test('repeated searches require a continuous known raw route', () => {
  for (const [transcript, expected] of [
    [{ modelId: astra, provider: 'private' }, 1],
    [{ modelId: sol, provider: 'private' }, 0],
    [{ modelId: astra, provider: 'another' }, 0],
    [{ modelId: `alias/${astra}`, provider: 'private' }, 0],
    [{ modelId: astra }, 0],
    [undefined, 0],
  ]) {
    const atRoute = (message) => ({ ...message, meta: { transcript } });
    const grep = (id) => call(id, 'grep', { pattern: 'x' });
    const { counts } = sample([
      grep('c'),
      result('c'),
      atRoute(call('d', 'list', {})),
      result('d'),
      grep('e'),
      result('e'),
    ]);
    assert.equal(counts.repeatedSearches ?? 0, expected);
    assert.equal(counts.searches, 2);
  }
  const { counts } = sample(['a', 'b'].flatMap((id) => [{ ...grep(id, 'x'), meta: {} }, result(id)]));
  assert.equal(counts.repeatedSearches, undefined);
});

test('browser target comparison accepts flat, nested and JSON object inputs and rejects ambiguous shapes', () => {
  const click = { action: 'click', tab: 'a', ref: 'e1' };
  const input = { tab: 'a', ref: 'e1', settleMs: 100 };
  for (const [args, relation] of [
    [{ action: 'click', ...input }, 'sameTarget'],
    [{ action: 'click', input }, 'sameTarget'],
    [{ action: 'click', input: JSON.stringify(input) }, 'sameTarget'],
    [{ action: 'click', input: { ...input, ref: 'e2' } }, 'differentTarget'],
    [{ ...click, input }, 'unknownTarget'],
    [{ action: 'click', input: '{bad' }, 'unknownTarget'],
    [{ action: 'click', input: '[]' }, 'unknownTarget'],
    [{ action: 'click', input: null }, 'unknownTarget'],
  ]) {
    const { counts } = sample([
      call('a', 'browser', click),
      result('a', 'error'),
      call('b', 'browser', args),
      result('b'),
    ]);
    assert.equal(counts[relation], 1);
    assert.equal(counts.changedAfterError, 1);
    assert.equal(counts.sameTargetNormal ?? 0, Number(relation === 'sameTarget'));
  }
});

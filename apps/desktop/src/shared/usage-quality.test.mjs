import assert from 'node:assert/strict';
import test from 'node:test';
import { idleThreads, measurePage, qualitySample, readUsageQuality } from './usage-quality.ts';

const astra = 'gpt-6.3-astra';
const sol = 'gpt-6.2-sol';
const call = (id, name, args, modelId = astra) => ({
  role: 'assistant',
  meta: { transcript: { modelId, provider: 'private' } },
  toolCalls: [{ id, name, arguments: args }],
});
const result = (toolCallId, toolKind = 'normal') => ({ role: 'tool', toolCallId, toolKind });
// A read result carrying the tool's record of the requested literals it delivered.
const delivered = (toolCallId, ...paths) => ({
  ...result(toolCallId),
  toolMeta: { code: 'read_targets', delivered: paths },
});
function sample(messages) {
  const out = qualitySample();
  measurePage(out, { messages, messageCount: messages.length + 3 }, 2);
  return out;
}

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

test('same path after a successful edit, exact repeat after a successful search, no carry across mutations', () => {
  const { counts } = sample([
    call('a', 'edit', { file_path: 'p', old_string: 'old', new_string: 'new' }),
    result('a'),
    call('b', 'read', { file_path: ['q', 'p'] }),
    delivered('b', 'q', 'p'),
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

test('an unsuccessful or unfinished read does not count as an immediate reread', () => {
  for (const kind of ['error', 'skipped', undefined]) {
    const { counts } = sample([
      call('a', 'edit', { file_path: 'p', op: null, old_string: 'old', new_string: 'new' }),
      result('a'),
      call('b', 'read', { file_path: 'p' }),
      ...(kind ? [result('b', kind)] : []),
    ]);
    assert.equal(counts.successfulPathEdits, 1);
    assert.equal(counts.immediateRereads ?? 0, 0, kind ?? 'missing result');
    assert.equal(counts.rereadUnknownResult ?? 0, 0, kind ?? 'missing result');
  }
});

test('an overwrite is a content edit and can be reread', () => {
  const { counts } = sample([
    call('a', 'edit', { file_path: 'p', op: 'overwrite', new_string: 'new' }),
    result('a'),
    call('b', 'read', { file_path: 'p' }),
    delivered('b', 'p'),
  ]);
  assert.equal(counts.successfulPathEdits, 1);
  assert.equal(counts.immediateRereads, 1);
});

test('a move is counted separately even when its destination is read', () => {
  const { counts } = sample([
    call('a', 'edit', { file_path: 'from', op: 'move', to: 'to' }),
    result('a'),
    call('b', 'read', { file_path: 'to' }),
    delivered('b', 'to'),
  ]);
  assert.equal(counts.successfulPathEdits ?? 0, 0);
  assert.equal(counts.immediateRereads ?? 0, 0);
  assert.equal(counts.successfulPathMoves, 1);
});

test('a delete is counted separately, with or without a failed read of the original', () => {
  for (const next of [[], [call('b', 'read', { file_path: 'p' }), result('b', 'error')]]) {
    const { counts } = sample([call('a', 'edit', { file_path: 'p', op: 'delete' }), result('a'), ...next]);
    assert.deepEqual([counts.successfulPathEdits ?? 0, counts.immediateRereads ?? 0], [0, 0]);
    assert.equal(counts.successfulPathDeletes, 1);
  }
});

test('an edit targets file_path, or path when file_path is missing or empty', () => {
  for (const target of [
    { file_path: 'p' },
    { path: 'p' },
    { file_path: '', path: 'p' },
    { file_path: 'p', path: 'q' },
  ]) {
    const context = JSON.stringify(target);
    const moved = sample([call('a', 'edit', { ...target, op: 'move', to: 'to' }), result('a')]).counts;
    assert.equal(moved.successfulPathMoves, 1, context);
    const deleted = sample([call('a', 'edit', { ...target, op: 'delete' }), result('a')]).counts;
    assert.equal(deleted.successfulPathDeletes, 1, context);
    const edited = sample([
      call('a', 'edit', { ...target, old_string: 'old', new_string: 'new' }),
      result('a'),
      call('b', 'read', { file_path: 'p' }),
      delivered('b', 'p'),
    ]).counts;
    assert.deepEqual([edited.successfulPathEdits, edited.immediateRereads], [1, 1], context);
  }
});

test('a normal read is a reread only of the targets it records as delivered', () => {
  const eleven = [...Array.from({ length: 10 }, (_, n) => `f${n}`), 'p'];
  const record = (toolMeta) => ({ ...result('b'), toolMeta });
  for (const [context, targets, read, expected] of [
    ['delivered', 'p', delivered('b', 'p'), [1, 0]],
    ['skipped over the per-call limit', eleven, delivered('b', ...eleven.slice(0, 10)), [0, 0]],
    ['a missing path answered normally', 'p', delivered('b'), [0, 0]],
    ['no record', 'p', result('b'), [0, 1]],
    ['a record that is not a list', 'p', record({ code: 'read_targets', delivered: 'p' }), [0, 1]],
    ['a record of another kind', 'p', record({ code: 'shell_exit', delivered: ['p'] }), [0, 1]],
  ]) {
    for (const next of [[], [{ role: 'user' }], [call('c', 'list', {}), result('c')]]) {
      const { counts, byModel } = sample([
        call('a', 'edit', { file_path: 'p', old_string: 'old', new_string: 'new' }),
        result('a'),
        call('b', 'read', { file_path: targets }),
        read,
        ...next,
      ]);
      for (const group of [counts, byModel[astra]]) {
        assert.deepEqual([group.immediateRereads ?? 0, group.rereadUnknownResult ?? 0], expected, context);
        assert.equal(group.successfulPathEdits, 1, context);
      }
    }
  }
});

test('an unknown reread counts once per edit and a recorded delivery in the same batch settles it', () => {
  const edits = [
    batch(
      call('a', 'edit', { file_path: 'p' }),
      call('b', 'edit', { file_path: 'p' }),
      call('c', 'edit', { file_path: 'q' })
    ),
    result('a'),
    result('b'),
    result('c'),
    batch(call('d', 'read', { file_path: 'p' }), call('e', 'read', { file_path: ['p'] })),
  ];
  for (const [context, reads, expected] of [
    ['two reads without a record', [result('d'), result('e')], [0, 2]],
    ['a record after a read without one', [result('d'), delivered('e', 'p')], [2, 0]],
    ['a record before a read without one', [delivered('d', 'p'), result('e')], [2, 0]],
    ['a record that leaves the path out', [delivered('d'), result('e')], [0, 2]],
    ['records that leave the path out', [delivered('d'), delivered('e', 'q')], [0, 0]],
  ]) {
    const { counts } = sample([...edits, ...reads]);
    assert.deepEqual([counts.immediateRereads ?? 0, counts.rereadUnknownResult ?? 0], expected, context);
    assert.equal(counts.successfulPathEdits, 3, context);
  }
});

test('an edit the sample stops before settling is unobserved, neither reread nor unknown', () => {
  const edit = [call('a', 'edit', { file_path: 'p', old_string: 'old', new_string: 'new' }), result('a')];
  const reads = batch(call('b', 'read', { file_path: 'p' }), call('c', 'read', { file_path: ['p'] }));
  const measure = (messages, outside, start) => {
    const out = qualitySample();
    measurePage(out, { messages, messageCount: (start ?? 0) + messages.length + outside, start });
    const { counts } = out;
    assert.equal(counts.successfulPathEdits, 1);
    return [counts.immediateRereads ?? 0, counts.rereadUnknownResult ?? 0, counts.rereadUnobserved ?? 0];
  };
  for (const [context, messages, cut, whole] of [
    ['the reread has no result in the sample', [...edit, call('b', 'read', { file_path: 'p' })], [0, 0, 1], [0, 0, 0]],
    ['the next batch is outside the sample', edit, [0, 0, 1], [0, 0, 0]],
    ['a read without a record beside an unseen one', [...edit, reads, result('b')], [0, 0, 1], [0, 1, 0]],
    ['the unseen read names another path', [...edit, call('b', 'read', { file_path: 'q' })], [0, 0, 0], [0, 0, 0]],
    ['a user message ended the turn', [...edit, { role: 'user' }], [0, 0, 0], [0, 0, 0]],
    ['the reread settled', [...edit, call('b', 'read', { file_path: 'p' }), delivered('b', 'p')], [1, 0, 0], [1, 0, 0]],
  ]) {
    assert.deepEqual(measure(messages, 1), cut, `${context}, cut short`);
    assert.deepEqual(measure(messages, 0), whole, `${context}, whole context`);
    assert.deepEqual(measure(messages, 0, 7), whole, `${context}, latest page`);
  }
});

test('a first page cut before the reread result leaves the edit unobserved and the latest page settles it', async () => {
  const users = (length) => Array.from({ length }, () => ({ role: 'user' }));
  const edit = [call('a', 'edit', { file_path: 'p' }), result('a')];
  const sampled = async (all, position) => {
    const read = async (method, { start, limit }) =>
      method === 'thread/list'
        ? { data: [{ id: 't' }] }
        : { messages: all.slice(start, start + limit), messageCount: all.length };
    const { counts } = await readUsageQuality(read, new AbortController().signal, { position });
    return [counts.successfulPathEdits ?? 0, counts.immediateRereads ?? 0, counts.rereadUnobserved ?? 0];
  };
  const reread = [...users(97), ...edit, call('b', 'read', { file_path: 'p' }), delivered('b', 'p')];
  assert.deepEqual(await sampled(reread, 'first'), [1, 0, 1]);
  assert.deepEqual(await sampled(reread, 'latest'), [1, 1, 0]);
  // The latest page starts past the first message and still reaches the end of the context.
  const ending = [...users(99), ...edit];
  assert.deepEqual(await sampled(ending, 'first'), [0, 0, 0]);
  assert.deepEqual(await sampled(ending, 'latest'), [1, 0, 0]);
});

test('rereads match literal paths in ranged batches and legacy reads once per edit', () => {
  for (const [args, expected] of [
    [{ file_path: ['q', { file_path: 'p', offset: 5, limit: 2 }] }, 1],
    [{ file_path: [{ file_path: 'p' }, 'p'] }, 1],
    [{ path: 'p' }, 1],
    ['p', 0],
    [{ path: [{ path: 'p', limit: 2 }] }, 1],
    [{ path: [{ file_path: 'p' }] }, 1],
    [{ file_path: [{ path: 'p' }, null, ['p'], { file_path: 'P' }] }, 0],
    [{ file_path: 'p', path: 'q' }, 0],
    [{ file_path: [{ file_path: 'q', text: 'p' }] }, 0],
  ]) {
    const { counts } = sample([
      call('a', 'edit', { file_path: 'p' }),
      result('a'),
      call('b', 'read', args),
      delivered('b', 'p'),
    ]);
    assert.equal(counts.immediateRereads ?? 0, expected, JSON.stringify(args));
  }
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

function batch(...calls) {
  return { ...calls[0], toolCalls: calls.flatMap((m) => m.toolCalls) };
}
const grep = (id, pattern) => call(id, 'grep', { pattern });
const failed = (id) => result(id, 'error');

test('the failed sibling can be anywhere in the batch and results can arrive out of order', () => {
  for (const reverse of [false, true]) {
    const results = [failed('a'), result('b'), result('c'), result('e')];
    const counts = sample([
      batch(grep('a', 'a'), grep('b', 'b'), grep('c', 'c'), call('e', 'edit', { file_path: 'p' })),
      ...(reverse ? results.reverse() : results),
      batch(
        call('x', 'list', {}),
        grep('r', 'fixed'),
        call('y', 'read', { file_path: ['p', 'q'] }),
        call('z', 'read', { file_path: 'p' })
      ),
      delivered('z', 'p'),
      result('r'),
      delivered('y', 'p', 'q'),
      result('x'),
    ]).counts;
    assert.equal(counts.changedPairNormal, 1);
    assert.equal(counts.changedPairCompleted, 1);
    assert.equal(counts.immediateRereads, 1);
    assert.equal(counts.calls, 8);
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

test('latest samples use a count-only probe, exclude older and undated threads and bound transfers', async () => {
  const since = Date.parse('2026-12-18T00:00:00+09:00');
  const data = [
    { id: 'old', createdAt: since - 1 },
    { id: 'undated' },
    { id: 'first', createdAt: '2026-12-17T15:00:00Z' },
    { id: 'last', createdAt: since + 1 },
  ];
  assert.deepEqual(
    idleThreads({ data }, 10, since, since + 1).map((t) => t.id),
    ['first']
  );
  const reads = [];
  const out = await readUsageQuality(
    async (method, p) => {
      if (method === 'thread/list') return { data };
      reads.push([p.threadId, p.start, p.limit]);
      const history =
        p.threadId === 'first'
          ? [...Array(101).fill({ role: 'user' }), call('e', 'git', {}), failed('e')]
          : [call('t', 'todo', {}), result('t')];
      return { messages: history.slice(p.start, p.start + p.limit), messageCount: history.length };
    },
    new AbortController().signal,
    { since, position: 'latest' }
  );
  assert.deepEqual(reads, [
    ['first', 0, 0],
    ['first', 3, 100],
    ['last', 0, 0],
    ['last', 0, 100],
  ]);
  assert.equal(out.sessions, 2);
  assert.equal(out.counts.messagesSampled, 102);
  assert.equal(out.counts.messagesOutsideSample, 3);
  assert.equal(out.counts.calls, 1);
  assert.equal(out.legacy.counts.errors, 1);
  assert.equal(out.legacy.byModel[astra].calls, 1);
});

test('changed or truncated contexts fail closed and cancellation stops the second request', async () => {
  const controller = new AbortController();
  for (const messageCount of [1, 2]) {
    const out = await readUsageQuality(
      async (method, p) =>
        method === 'thread/list'
          ? { data: [{ id: 'a' }] }
          : {
              messageCount: p.limit ? messageCount : 1,
              messages: p.limit && messageCount === 2 ? [grep('x', 'q'), result('x')] : [],
            },
      controller.signal,
      { position: 'latest' }
    );
    assert.equal(out.unavailable, 1);
    assert.equal(out.sessions, 0);
    assert.equal(out.counts.calls, undefined);
  }
  const reads = [];
  await assert.rejects(
    readUsageQuality(
      async (method, p) => {
        if (method === 'thread/list') return { data: [{ id: 'a' }] };
        reads.push(p.limit);
        controller.abort();
        return { messages: [], messageCount: 100 };
      },
      controller.signal,
      { position: 'latest' }
    ),
    { name: 'AbortError' }
  );
  assert.deepEqual(reads, [0]);
});

test('an incomplete batch cannot imply a retry or a reread and mixed edits invalidate search history', () => {
  const { counts } = sample([
    batch(grep('a', 'x'), call('b', 'edit', { file_path: 'p' }), grep('missing', 'z')),
    result('b'),
    failed('a'),
    batch(call('c', 'read', { file_path: 'p' }), grep('d', 'x'), call('e', 'edit', { file_path: 'q' })),
    delivered('c', 'p'),
    result('d'),
    result('e'),
    grep('f', 'x'),
    result('f'),
  ]);
  assert.equal(counts.unmatchedCalls, 1);
  assert.equal(counts.unchangedAfterError, undefined);
  assert.equal(counts.immediateRereads, undefined);
  assert.equal(counts.rereadUnknownResult, undefined);
  assert.equal(counts.repeatedSearches, undefined);
});

test('distinct path edits in one response can both be reread in a single read', () => {
  const { counts } = sample([
    batch(call('a', 'edit', { file_path: 'p' }), call('b', 'edit', { file_path: 'q' })),
    result('b'),
    result('a'),
    call('c', 'read', { file_path: ['p', 'p', 'q'] }),
    delivered('c', 'p', 'q'),
  ]);
  assert.equal(counts.successfulPathEdits, 2);
  assert.equal(counts.immediateRereads, 2);
});

test('rereads count per edit when multiple edits change the same path', () => {
  for (const [kind, rereads] of [
    ['normal', 2],
    ['error', 0],
  ]) {
    const { counts, byModel } = sample([
      batch(
        call('a', 'edit', { file_path: 'p', old_string: 'old first', new_string: 'new first' }),
        call('b', 'edit', { file_path: 'p', old_string: 'old second', new_string: 'new second' })
      ),
      result('a'),
      result('b'),
      call('c', 'read', { file_path: 'p' }),
      kind === 'normal' ? delivered('c', 'p') : result('c', kind),
    ]);
    for (const [bucket, group] of [
      ['aggregate', counts],
      [astra, byModel[astra]],
    ]) {
      const context = `${bucket} with ${kind} read`;
      assert.equal(group.successfulPathEdits, 2, context);
      assert.equal(group.immediateRereads ?? 0, rereads, context);
    }
  }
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

test('shell exit facts are distinct from tool responses, and output text cannot certify an outcome', () => {
  const args = { command: 'private' };
  const pair = [call('a', 'shell', args), failed('a'), call('b', 'shell', { ...args, timeout_ms: 90 })];
  for (const [meta, key] of [
    [{ code: 'shell_exit', exitCode: 1 }, 'shellExitNonzero'],
    [{ code: 'shell_exit', exitCode: 0 }, 'shellExitZero'],
    [{ code: 'shell_queued' }, 'shellQueued'],
    [{ code: 'shell_background' }, 'shellBackground'],
    [{ code: 'shell_exit' }, 'followupUnknownResult'],
    [undefined, 'followupUnknownResult'],
  ]) {
    const out = sample([...pair, { ...result('b'), toolMeta: meta, content: '[exit code: 0] private' }]);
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

test('rereads and repeated searches require a continuous known raw route', () => {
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
      call('a', 'edit', { file_path: 'p' }),
      result('a'),
      atRoute(call('b', 'read', { file_path: 'p' })),
      delivered('b', 'p'),
      grep('c'),
      result('c'),
      atRoute(call('d', 'list', {})),
      result('d'),
      grep('e'),
      result('e'),
    ]);
    assert.equal(counts.immediateRereads ?? 0, expected);
    assert.equal(counts.repeatedSearches ?? 0, expected);
    assert.equal(counts.successfulPathEdits, 1);
    assert.equal(counts.searches, 2);
  }
  const unknown = (id, name) => ({ ...call(id, name, { file_path: 'p' }), meta: {} });
  const { counts } = sample(
    ['edit', 'read', 'grep', 'grep'].flatMap((name, i) => [unknown(String(i), name), result(String(i))])
  );
  assert.equal(counts.immediateRereads, undefined);
  assert.equal(counts.rereadUnknownResult, undefined);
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

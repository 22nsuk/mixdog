import assert from 'node:assert/strict';
import test from 'node:test';
import { measureRecovery, recoverySample } from './recovery.mjs';

const astra = 'gpt-6.3-astra';
const user = { role: 'user' };
const call = (id, action) => ({ id, name: 'browser', arguments: { action, input: 'private' } });
const batch = (...toolCalls) => ({ role: 'assistant', meta: { transcript: { provider: 'private', modelId: astra } }, toolCalls });
const result = (toolCallId, content) => ({ role: 'tool', toolCallId, toolKind: content ? 'error' : 'normal', content });
const error = [batch(call('a', 'click')), result('a', 'private ref is stale or unknown; take a fresh snapshot first')];
const snapshot = [batch(call('b', 'snapshot')), result('b')];
const click = [batch(call('c', 'click')), result('c')];

test('context estimates count only recorded notices, break at compaction and never bridge pages', () => {
  const sample = recoverySample();
  const line =
    '[mixdog-runtime] Context last measured: 144000/200000 tokens (72%). Automatic compaction: trigger 200000 tokens.';
  const measured = { ...batch(), turnReminder: 'private\n' + line };
  const compacted = { ...batch(), turnReminder: line.replace('last measured', 'after compaction (estimated)') };
  measureRecovery(sample, [
    measured,
    measured,
    user,
    measured,
    compacted,
    user,
    measured,
    { role: 'user', turnReminder: line },
  ]);
  measureRecovery(sample, [user, measured]);
  assert.deepEqual(sample.context, {
    measured: 5,
    afterCompaction: 1,
    identicalAcrossTurns: 1,
    estimatedTextTokens: 5 * 28 + Math.ceil(compacted.turnReminder.length / 4),
  });
  assert.doesNotMatch(JSON.stringify(sample), /private/);
});

test('Astra recovery distinguishes direct attempts, refreshed attempts and failed retries', () => {
  const sample = recoverySample();
  measureRecovery(sample, [
    ...error,
    ...snapshot,
    ...click,
    user,
    ...error,
    ...click,
    user,
    ...error,
    ...snapshot,
    click[0],
    result('c', 'other'),
  ]);
  assert.deepEqual(sample.astraBrowser, {
    calls: 8,
    errors: 4,
    staleSignals: 3,
    isolatedSignals: 3,
    freshSnapshots: 2,
    retriesAfterSnapshot: 2,
    normalAfterSnapshot: 1,
    directRetries: 1,
    directNormal: 1,
  });
  assert.doesNotMatch(JSON.stringify(sample), /private/);
});

test('ignore ambiguous batches, route changes, user boundaries, missing results and different actions', () => {
  const sample = recoverySample();
  measureRecovery(sample, [
    batch(call('a', 'click'), call('b', 'snapshot')),
    result('b'),
    error[1],
    ...click,
    ...error,
    user,
    ...click,
    ...error,
    { role: 'assistant' },
    ...click,
    ...error,
    snapshot[0],
    ...click,
    ...error,
    batch(call('d', 'press')),
    result('d'),
    ...click,
    ...error,
  ]);
  measureRecovery(sample, click);
  assert.equal(sample.astraBrowser.staleSignals, 6);
  assert.equal(sample.astraBrowser.isolatedSignals, 5);
  assert.equal(sample.astraBrowser.directRetries, 0);
  assert.equal(sample.astraBrowser.retriesAfterSnapshot, 0);
});

test('Astra leaf grouping never bridges provider, raw model or missing route boundaries', () => {
  const modelId = 'private/GPT-6.3-Astra';
  const routed = (batch, provider, id = modelId) => ({ ...batch, meta: { transcript: { provider, modelId: id } } });
  for (const [provider, id, count] of [
    ['private', modelId, 1],
    ['other', modelId, 0],
    ['private', astra, 0],
    [undefined, modelId, 0],
  ]) {
    const sample = recoverySample();
    measureRecovery(sample, [
      routed(error[0], 'private'),
      error[1],
      routed(snapshot[0], provider, id),
      snapshot[1],
      routed(click[0], 'private'),
      click[1],
    ]);
    assert.equal(sample.astraBrowser.calls, 3);
    assert.equal(sample.astraBrowser.retriesAfterSnapshot, count);
    assert.equal(sample.astraBrowser.directRetries, 0);
    assert.doesNotMatch(JSON.stringify(sample), /private/);
  }
});

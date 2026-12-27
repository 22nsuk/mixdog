import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { WebSocketServer } from 'ws';
import { measureRecovery, recoverySample } from './recovery.mjs';

const astra = 'gpt-6.3-astra';
const user = { role: 'user' };
const call = (id, action) => ({ id, name: 'browser', arguments: { action, input: 'private' } });
const batch = (...toolCalls) => ({
  role: 'assistant',
  meta: { transcript: { provider: 'private', modelId: astra } },
  toolCalls,
});
const result = (toolCallId, content) => ({ role: 'tool', toolCallId, toolKind: content ? 'error' : 'normal', content });
const error = [batch(call('a', 'click')), result('a', 'private ref is stale or unknown; take a fresh snapshot first')];
const snapshot = [batch(call('b', 'snapshot')), result('b')];
const click = [batch(call('c', 'click')), result('c')];

test('Astra recovery follows bridge results by wire ID across direct and deferred calls', () => {
  const direct = recoverySample();
  const bridged = recoverySample();
  measureRecovery(direct, [...error, ...snapshot, ...click]);
  const wrap = ([message, reply]) => {
    const [{ id, arguments: args }] = message.toolCalls;
    return [batch({ id, name: 'call_tool', arguments: { name: ' Browser ', arguments: args } }), reply];
  };
  measureRecovery(bridged, [...wrap(error), ...snapshot, ...wrap(click)]);
  assert.equal(direct.astraBrowser.normalAfterSnapshot, 1);
  assert.deepEqual(bridged, direct);
});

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

const execFileAsync = promisify(execFile);
const cli = fileURLToPath(new URL('./harness-metrics.mjs', import.meta.url));

async function serveSample(t, failure) {
  const runtime = await mkdtemp(join(tmpdir(), 'harness-metrics-'));
  t.after(() => rm(runtime, { recursive: true, force: true }));
  const server = new WebSocketServer({ port: 0, host: '127.0.0.1' });
  t.after(
    () =>
      new Promise((resolve) => {
        for (const socket of server.clients) socket.terminate();
        server.close(resolve);
      })
  );
  await once(server, 'listening');
  await writeFile(
    join(runtime, 'daemon.json'),
    JSON.stringify({ core: { state: 'serving', rpc: { port: server.address().port } }, endpoints: { session: {} } })
  );
  const threads = [1, 2, 3].map((compactCount) => ({ id: `private-session-${compactCount}`, compactCount }));
  const messages = [batch(call('private-call', 'click')), result('private-call')];
  const probes = [];
  server.on('connection', (socket) => {
    socket.on('message', (data) => {
      const { id, method, params } = JSON.parse(data.toString());
      if (id === undefined) return;
      const thread = threads.find((thread) => thread.id === params?.threadId);
      let response;
      if (method === 'initialize') response = { result: { serverInstanceId: 'fixture' } };
      else if (method === 'thread/list') response = { result: { data: threads } };
      else if (method === 'thread/modelMessages/list') {
        if (!params.limit) probes.push(thread.id);
        const changed = failure === 'page' && thread === threads[1] && !params.limit;
        response = { result: { messages: params.limit ? messages : [], messageCount: changed ? 1 : 2 } };
      } else if (method === 'thread/contextStatus') {
        const tokens = thread.compactCount * 10;
        response =
          failure === 'context' && thread === threads[1]
            ? { error: { code: -32603, message: 'private-context' } }
            : {
                result: {
                  inspection: { entries: [{ category: 'system', tokens }] },
                  usage: { totalInputTokens: tokens * 2 },
                },
              };
      } else response = { error: { code: -32601, message: 'Unexpected fixture request' } };
      socket.send(JSON.stringify({ id, ...response }));
    });
  });
  return {
    probes,
    run: (...args) =>
      execFileAsync(process.execPath, ['--import', 'tsx', cli, '--runtime', runtime, '--position', 'latest', ...args], {
        timeout: 30_000,
      }),
  };
}

function assertAvailableSample(report) {
  assert.deepEqual([report.selected, report.sessions, report.unavailable], [3, 2, 1]);
  assert.equal(report.counts.messagesSampled, 4);
  assert.equal(report.counts.compactions, 4);
  assert.equal(report.byModel[astra]['calls.browser'], 2);
  assert.deepEqual(report.rates, {
    all: { errors: 0, todoShare: 0, 'errors.browser': 0 },
    byModel: { [astra]: { errors: 0, todoShare: 0, 'errors.browser': 0 } },
    legacy: { all: {}, byModel: {} },
  });
  assert.equal(report.recovery.astraBrowser.calls, 2);
  assert.deepEqual(report.tokens, { system: 40, totalInputTokens: 80 });
}

test('the CLI skips a changed latest page and still measures the next session', async (t) => {
  const { run } = await serveSample(t, 'page');
  const { stdout, stderr } = await run();
  const report = JSON.parse(stdout);
  assertAvailableSample(report);
  assert.deepEqual(report.tokenCoverage, { attempted: 2, succeeded: 2, unavailable: 0 });
  assert.doesNotMatch(stdout + stderr, /private-/);
});

test('the CLI discards a session with a failed token snapshot from all aggregates', async (t) => {
  const { run } = await serveSample(t, 'context');
  const { stdout, stderr } = await run();
  const report = JSON.parse(stdout);
  assertAvailableSample(report);
  assert.deepEqual(report.tokenCoverage, { attempted: 3, succeeded: 2, unavailable: 1 });
  assert.doesNotMatch(stdout + stderr, /private-/);
});

test('the CLI in strict mode stops on the first unavailable session without reporting', async (t) => {
  const { run, probes } = await serveSample(t, 'page');
  await assert.rejects(run('--strict'), (error) => {
    assert.equal(error.code, 1);
    assert.equal(error.stdout, '');
    assert.match(error.stderr, /Model message sampling failed/);
    return true;
  });
  assert.deepEqual(probes, ['private-session-1', 'private-session-2']);
});

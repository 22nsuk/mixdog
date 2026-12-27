import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { tempDirFor } from '../lib/scoped-temp.mjs';
import { measureLogs, measureSession, sample, summarize } from './delegation.mjs';

const header = (agent = 'lead') => ({
  k: 'session',
  header: { inline: { agent, parentSessionId: agent === 'lead' ? null : 'private' } },
});
const run = (rid, at, phase = 'started') => ({ k: 'run', rid, at, phase });
const end = (rid, at) => run(rid, at, 'completed');
const item = (turn, role, inline) => ({ k: 'item', turn, form: 'message', role, body: { inline } });
const user = (turn) => ({ ...item(turn, 'user', { content: 'private' }), op: { method: 'turn/start' } });
const notify = (turn, surface, id, status) => item(turn, 'user', { meta: { execution: { surface, id, status } } });
const call = (id, name, args = {}) => ({ id, name, arguments: args });
const spawn = (id, agent, tag) => call(id, 'agent', { action: 'spawn', agent, tag });
const send = (id, tag) => call(id, 'agent', { action: 'send', tag });
const batch = (turn, ...toolCalls) => item(turn, 'assistant', { toolCalls });
const result = (id, opts = {}) => item('unused', 'tool', { toolCallId: id, toolKind: 'normal', ...opts });
const tokens = (n) => ({
  k: 'meta',
  change: { inline: { set: { totalInputTokens: n, totalUncachedInputTokens: n, totalOutputTokens: n * 2 } } },
});
const measure = (...events) => {
  const report = sample();
  measureSession(report, [header(), ...events], 10, 40);
  return summarize(report, true);
};

const detailed = (...events) => {
  const report = sample({ details: true });
  measureSession(report, [header(), ...events], 10, 40);
  return summarize(report, true);
};

test('request timing separates overlapping runs, gaps and clipped or unfinished work', () => {
  const history = [
    user('a'),
    run('a', 10),
    run('a', 11, 'attempt'),
    run('b', 12),
    end('b', 15),
    end('a', 17),
    run('c', 20),
    run('c', 24, 'interrupted'),
    user('d'),
    run('d', 25),
    run('d', 28, 'failed'),
    user('e'),
    run('e', 30),
    end('e', 44),
    run('f', 45),
    end('f', 48),
  ];
  const r = detailed(...history);
  assert.equal(r.rows[0].elapsedMs, 14);
  assert.equal(r.rows[0].requestSpanMs, 14);
  assert.equal(r.rows[0].leadRunUnionMs, 11);
  assert.equal(r.rows[0].betweenLeadRunsMs, 3);
  assert.equal(r.rows[1].requestSpanMs, 3);
  assert.equal(r.rows[2].requestSpanMs, 14);
  assert.equal(r.rows[2].crossesBefore, true);
  const open = detailed(user('a'), run('a', 10), end('a', 15), run('b', 18));
  assert.equal(open.details.incompleteRequests, 1);
  assert.equal(open.rows[0].requestSpanMs, null);
  assert.equal(open.rows[0].betweenLeadRunsMs, null);
  assert.equal(open.rows[0].leadRunUnionMs, 5);
  assert.equal(measure(...history).details, undefined);
  assert.equal(measure(...history).rows[0].requestSpanMs, undefined);
});

test('structured starts track distinct jobs independently of sends, task cards and terminal delivery', () => {
  const r = detailed(
    user('a'),
    run('a', 10),
    batch('a', spawn('s', 'advisor', 'plan')),
    result('s', { agentTaskIds: ['private-one', 'two', 'two'] }),
    notify('a', 'agent', 'private-one', 'completed'),
    notify('a', 'agent', 'private-one', 'completed'),
    batch('a', call('edit', 'edit'), call('read', 'task'), send('q', 'plan')),
    result('edit'),
    result('read', { toolMeta: { code: 'task-completion', executionId: 'two', status: 'failed' } }),
    result('q', { agentTaskIds: [], content: 'agent message queued\ntarget: plan\nagent: advisor' }),
    batch('a', call('after', 'edit'), spawn('old', 'worker', 'w')),
    result('after'),
    result('old', { content: 'agent task: legacy' }),
    notify('a', 'agent', 'legacy', 'cancelled'),
    end('a', 20)
  );
  assert.equal(r.roles.advisor.send, 1);
  assert.equal(r.rows[0].writesAwaitingAdvice, 1);
  assert.equal(r.details.agentTasks.started, 3);
  assert.equal(r.details.agentTasks.fromText, 1);
  assert.equal(r.details.agentTasks.terminal, 3);
  assert.equal(r.details.agentTasks.noStart, 1);
  assert(!JSON.stringify(r).includes('private-one'));
});

test('an accepted Advisor send distinguishes no start from missing legacy evidence', () => {
  for (const replay of [measure, detailed]) {
    for (const structured of [true, false]) {
      const r = replay(
        user('a'),
        run('a', 10),
        batch('a', send('q', 'plan')),
        result('q', {
          content: 'agent message queued\ntarget: plan sess_plan\nagent: advisor',
          ...(structured ? { agentTaskIds: [] } : {}),
        }),
        batch('a', call('e', 'write')),
        result('e'),
        end('a', 14)
      );
      assert.equal(r.untrackedAdvice, structured ? 0 : 1);
      assert.equal(r.rows[0].advice, 1);
      assert.equal(r.rows[0].writesAwaitingAdvice, 0);
      if (r.details) {
        assert.equal(r.details.agentTasks.noStart, structured ? 1 : 0);
        assert.equal(r.details.agentTasks.started, 0);
      }
    }
  }
});

test('an explicit empty start list or conflicting text cannot invent a waiting task', () => {
  for (const ids of [[], ['actual']]) {
    const r = detailed(
      user('a'),
      run('a', 10),
      batch('a', spawn('s', 'advisor', 'a')),
      result('s', { agentTaskIds: ids, content: 'agent task: wrong\ntype: spawn' }),
      notify('a', 'agent', 'actual', 'completed'),
      batch('a', call('e', 'write')),
      result('e'),
      end('a', 12)
    );
    assert.equal(r.rows[0].writesAwaitingAdvice, 0);
    assert.equal(r.details.agentTasks.started, ids.length);
    assert.equal(r.details.agentTasks.conflicts, 1);
  }
});

test('cancel requests follow call order, terminal cancellation follows receipt order', () => {
  const check = (id, cwd = 'a') => call(id, 'shell', { command: 'npm test', cwd });
  const cancel = (id, task_id) => call(id, 'task', { action: 'cancel', task_id });
  const r = detailed(
    user('a'),
    run('a', 10),
    batch('a', check('a')),
    result('a', { toolMeta: { executionId: 'job' } }),
    batch('a', cancel('c', 'job'), check('b')),
    result('b', { toolMeta: { executionId: 'next' } }),
    result('c'),
    notify('a', 'shell', 'job', 'cancelled'),
    batch('a', cancel('d', 'next')),
    result('d', { toolKind: 'error' }),
    batch('a', check('x', 'different')),
    result('x'),
    end('a', 17)
  );
  assert.equal(r.roles.lead.cancelledTests, 1);
  assert.equal(r.roles.lead.laterTests, 1);
  assert.equal(r.details.testCancellations.requests, 2);
  assert.equal(r.details.testCancellations.followedByTest, 2);
  assert.equal(r.details.testCancellations.sameBatch, 1);
  assert.equal(r.details.testCancellations.sameCommand, 1);
  assert.equal(r.details.testCancellations.confirmed, 1);
});

test('a shortened cancellation uses the resolved job without moving a notification ahead of its call', () => {
  const check = (id) => call(id, 'shell', { command: 'npm test' });
  const r = detailed(
    user('a'),
    run('a', 1),
    batch('a', check('start')),
    result('start', { toolMeta: { executionId: 'private-full' } }),
    end('a', 3),
    run('wake', 11),
    batch(
      'wake',
      call('c', 'call_tool', { name: 'task', arguments: { action: 'CANCEL', task_id: 'short' } }),
      check('again')
    ),
    result('again'),
    result('c', { toolMeta: { code: 'task-view', executionId: 'private-full' } }),
    notify('wake', 'shell', 'private-full', 'cancelled'),
    end('wake', 14),
    user('new'),
    run('new', 16),
    batch('new', check('later')),
    result('later'),
    end('new', 19)
  );
  assert.equal(r.roles.lead.laterTests, 0);
  assert.equal(r.outsideRequestRuns, 1);
  assert.equal(r.details.testCancellations.requests, 1);
  assert.equal(r.details.testCancellations.sameBatch, 1);
  assert.equal(r.details.testCancellations.confirmed, 1);
  assert(!JSON.stringify(r).includes('private'));
});

test('a rejected cancel of the displayed shell ID still targets the same test across runs', () => {
  for (const role of ['lead', 'worker']) {
    const replay = (task_id) => {
      const report = sample({ details: true });
      const check = (id) => call(id, 'shell', { command: 'npm test', cwd: 'app' });
      measureSession(
        report,
        [
          header(role),
          run('old', 1),
          batch('old', check('same')),
          result('same', { toolMeta: { executionId: 'task-same' } }),
          batch('old', call('read', 'task', { action: 'read', task_id: 'bpzv7sn' })),
          result('read', { toolMeta: { code: 'task-view', executionId: 'task-same' } }),
          end('old', 4),
          run('a', 11),
          batch('a', call('c', 'task', { action: 'cancel', task_id, output: 'tail' }), check('next')),
          result('c', { toolKind: 'error' }),
          result('next'),
          notify('a', 'shell', 'task-same', 'cancelled'),
          end('a', 16),
        ],
        10,
        40
      );
      assert.equal(report.roles[role].cancelledTests, 1);
      return report.details.testCancellations;
    };
    const full = replay('task-same');
    assert.deepEqual(full, { requests: 1, confirmed: 1, followedByTest: 1, sameBatch: 1, sameCommand: 1 });
    assert.deepEqual(replay(' bpzv7sn '), full);
    assert.equal(replay('bpzv7s').requests, 0);
  }
});

test('a missing task name can be reused, while ambiguity survives another registration', () => {
  // These shell jobs share a short ID (mixdog-tools task_tool.rs).
  const name = 'bi6v2bf';
  const read = call('read', 'task', { action: 'read', task_id: name });
  const missing = result('read', { toolKind: 'error', content: 'Error: task not found: bi6v2bf' });
  const ambiguous = result('read', {
    toolKind: 'error',
    content: 'Error: "bi6v2bf" names more than one task: one, two.',
  });
  const start = call('x81986', 'shell', { command: 'npm test' });
  const launched = result('x81986', { toolMeta: { executionId: 'task-x81986' } });
  const previous = [
    batch('a', call('x141857', 'shell', { command: 'echo hello' })),
    result('x141857', { toolMeta: { executionId: 'task-x141857' } }),
  ];
  const known = { requests: 1, confirmed: 1, followedByTest: 1, sameBatch: 1, sameCommand: 1 };
  const unknown = { requests: 0, confirmed: 0, followedByTest: 0, sameBatch: 0, sameCommand: 0 };
  const replay = (...events) =>
    detailed(
      user('a'),
      run('a', 10),
      ...events,
      batch(
        'a',
        call('c', 'task', { action: 'cancel', task_id: name, output: 'tail' }),
        call('next', 'shell', { command: 'npm test' })
      ),
      result('c', { toolKind: 'error' }),
      result('next'),
      notify('a', 'shell', 'task-x81986', 'cancelled'),
      end('a', 20)
    ).details.testCancellations;

  assert.deepEqual(replay(batch('a', read), missing, batch('a', start), launched), known);
  assert.deepEqual(replay(...previous, batch('a', read), missing, batch('a', start), launched), known);
  assert.deepEqual(replay(batch('a', read), ambiguous, batch('a', start), launched), unknown);
  assert.deepEqual(replay(batch('a', read, start), missing, launched), known);
  assert.deepEqual(replay(batch('a', read, start), launched, missing), unknown);
  // A second observation of the same job via its full ID is not a new short-name candidate.
  assert.deepEqual(
    replay(
      batch('a', start),
      launched,
      batch('a', read),
      missing,
      batch('a', call('full', 'task', { action: 'read', task_id: 'task-x81986' })),
      result('full', { toolMeta: { code: 'task-view', executionId: 'task-x81986' } })
    ),
    unknown
  );
});

test('a short ID shared with a later non-test task requires a longer ID or an explicit resolution', () => {
  // Same pair as mixdog-tools/src/exec/tests/task_tool.rs.
  const replay = (task_id, toolMeta) =>
    detailed(
      user('a'),
      run('a', 10),
      batch('a', call('x81986', 'shell', { command: 'npm test' })),
      result('x81986', { toolMeta: { executionId: 'task-x81986' } }),
      batch('a', call('read', 'task', { action: 'read', task_id: 'bi6v2bf' })),
      result('read', { toolMeta: { code: 'task-view', executionId: 'task-x81986' } }),
      batch('a', call('x141857', 'shell', { command: 'echo hello' })),
      result('x141857', { toolMeta: { executionId: 'task-x141857' } }),
      batch('a', call('c', 'task', { action: 'cancel', task_id })),
      result('c', { toolKind: toolMeta ? 'normal' : 'error', toolMeta }),
      end('a', 20)
    ).details.testCancellations.requests;
  assert.equal(replay('bi6v2bf'), 0);
  assert.equal(replay('bi6v2bfw'), 0);
  assert.equal(replay('bi6v2bfl4k1hd2'), 1);
  assert.equal(replay('bi6v2bf', { code: 'task-view', executionId: 'task-x81986' }), 1);
});

test('a cancel cannot infer a unique test from a tag collision or a reported ambiguity', () => {
  const replay = (tag, content, close = false, task_id = 'bpzv7sn') =>
    detailed(
      user('a'),
      run('a', 10),
      batch('a', call('same', 'shell', { command: 'npm test' }), spawn('s', 'worker', tag)),
      result('same', { toolMeta: { executionId: 'task-same' } }),
      result('s', { agentTaskIds: ['worker-job'] }),
      ...(close
        ? [
            batch('a', call('end', 'agent', { action: 'close', tag })),
            result('end', { content: 'agent close: ok\nsessionId: sess_old\ntask_id: worker-job' }),
            notify('a', 'agent', 'worker-job', 'cancelled'),
          ]
        : []),
      batch('a', call('c', 'task', { action: 'cancel', task_id })),
      result('c', { toolKind: 'error', content }),
      end('a', 20)
    ).details.testCancellations.requests;
  assert.equal(replay('worker'), 1);
  assert.equal(replay('bpzv7sn'), 0);
  assert.equal(replay('bpzv7sn', 'Error: invalid output', true), 0);
  assert.equal(replay('bpzv7sn', 'Error: invalid output', true, 'task-same'), 1);
  assert.equal(replay('worker', 'Error: "bpzv7sn" names more than one task: one, two.'), 0);
});

test('all roles use the same task names without charging child dispatches to Lead', () => {
  const tag = 'bpzv7sn';
  const check = (id) => call(id, 'shell', { command: 'npm test' });
  for (const role of ['lead', 'worker', 'advanced-worker-2']) {
    const replay = (...agentEvents) => {
      const report = sample({ details: true });
      measureSession(
        report,
        [
          header(role),
          run('a', 10),
          batch('a', check('same')),
          result('same', { toolMeta: { executionId: 'task-same' } }),
          ...agentEvents,
          batch('a', call('c', 'task', { action: 'cancel', task_id: tag, output: 'tail' }), check('next')),
          result('c', { toolKind: 'error' }),
          result('next'),
          notify('a', 'shell', 'task-same', 'cancelled'),
          end('a', 20),
        ],
        10,
        40
      );
      assert.equal(report.roles[role].cancelledTests, 1);
      if (role !== 'lead') {
        assert.deepEqual(report.details.agentTasks, sample({ details: true }).details.agentTasks);
        assert.equal(report.failedDelegations, 0);
        assert.equal(report.untrackedAdvice, 0);
        assert.equal(report.roles.advisor, undefined);
      }
      return report.details.testCancellations;
    };
    const ambiguous = { requests: 0, confirmed: 0, followedByTest: 0, sameBatch: 0, sameCommand: 0 };
    const start = batch('a', spawn('s', 'advisor', tag));
    assert.deepEqual(replay(start, result('s', { agentTaskIds: ['job'] })), ambiguous, role);
    assert.deepEqual(
      replay(
        batch('a', call('s', 'agent', { action: 'send', sessionId: 'sess_child' })),
        result('s', { toolKind: 'error', agentTaskIds: ['job'] }),
        batch('a', call('v', 'agent', { action: 'status', task_id: 'job' })),
        result('v', {
          content: 'agent task: job\nstatus: running\ntype: send\ntarget: bpzv7sn sess_child\nagent: advisor',
        })
      ),
      ambiguous,
      role
    );
    assert.deepEqual(replay(start, result('s', { agentTaskIds: [] })), {
      requests: 1,
      confirmed: 1,
      followedByTest: 1,
      sameBatch: 1,
      sameCommand: 1,
    });
  }
});

test('a new user request ends follow-up tracking but keeps a late cancellation receipt', () => {
  const r = detailed(
    user('a'),
    run('a', 11),
    batch('a', call('start', 'shell', { command: 'pytest' })),
    result('start', { toolMeta: { executionId: 'job' } }),
    batch('a', call('cancel', 'task', { action: 'cancel', task_id: 'job' })),
    result('cancel'),
    end('a', 12),
    user('b'),
    run('b', 15),
    batch('b', call('new', 'shell', { command: 'pytest' })),
    result('new'),
    notify('b', 'shell', 'job', 'cancelled'),
    notify('b', 'shell', 'job', 'cancelled'),
    end('b', 25)
  );
  assert.equal(r.details.testCancellations.followedByTest, 0);
  assert.equal(r.details.testCancellations.confirmed, 1);
});

test('a terminal before an acknowledgement cannot reopen advice, and a task view starts nothing', () => {
  const r = detailed(
    user('a'),
    run('a', 12),
    batch('a', spawn('s', 'advisor', 'plan')),
    notify('a', 'agent', 'early', 'completed'),
    result('s', { agentTaskIds: ['early'], content: 'agent task: early\ntype: spawn' }),
    batch('a', call('edit', 'edit'), call('st', 'agent', { action: 'status', task_id: 'early' })),
    result('st', { agentTaskIds: [], content: 'agent task: early\ntype: spawn\ntarget: plan sess_review' }),
    result('edit'),
    end('a', 18)
  );
  assert.equal(r.details.agentTasks.started, 1);
  assert.equal(r.details.agentTasks.terminal, 1);
  assert.equal(r.details.agentTasks.noStart, 0);
  assert.equal(r.rows[0].writesAwaitingAdvice, 0);
});

test('a reversed clock cannot turn a completed run into a negative gap', () => {
  const r = detailed(user('a'), run('a', 15), end('a', 14));
  assert.equal(r.rows[0].elapsedMs, 0);
  assert.equal(r.rows[0].requestSpanMs, null);
  assert.equal(r.details.incompleteRequests, 1);
});

test('structured starts survive bounds and later notifications without importing old dispatches', () => {
  const r = detailed(
    user('old'),
    run('old', 1),
    batch('old', spawn('s', 'advisor', 'ask')),
    result('s', { agentTaskIds: ['before'] }),
    end('old', 6),
    user('now'),
    run('now', 10),
    batch('now', call('e', 'edit'), send('q', 'ask')),
    result('e'),
    result('q', { agentTaskIds: ['selected'] }),
    notify('now', 'agent', 'before', 'completed'),
    batch('now', call('f', 'edit')),
    result('f'),
    end('now', 24),
    notify('later', 'agent', 'selected', 'completed'),
    run('later', 41),
    end('later', 45)
  );
  assert.equal(r.rows[0].writesAwaitingAdvice, 2);
  assert.equal(r.rows[0].crossesBefore, true);
  assert.equal(r.rows[0].requestSpanMs, 14);
  assert.equal(r.roles.advisor.spawn, 0);
  assert.equal(r.roles.advisor.send, 1);
  assert.equal(r.details.agentTasks.started, 1);
  assert.equal(r.details.agentTasks.terminal, 1);
});

test('a failed send can start real advice without becoming a successful dispatch', () => {
  for (const replay of [measure, detailed]) {
    for (const target of [{ sessionId: 'sess_plan' }, { tag: 'plan' }, { sessionId: 'sess_unknown' }]) {
      const args = { action: 'send', ...target };
      const r = replay(
        user('old'),
        run('old', 1),
        batch('old', spawn('s', 'advisor', 'plan')),
        result('s', { content: 'agent task: first\ntype: spawn\ntarget: plan sess_plan' }),
        notify('old', 'agent', 'first', 'completed'),
        end('old', 4),
        user('a'),
        run('a', 10),
        batch('a', target.tag ? call('f', 'agent', args) : call('f', 'call_tool', { name: 'agent', arguments: args })),
        result('f', { toolKind: 'error', agentTaskIds: ['real'], content: 'Error: rewritten' }),
        batch('a', call('e', 'write'), call('h', 'shell', { command: 'git apply patch' })),
        result('e'),
        result('h'),
        notify('a', 'agent', 'real', 'completed'),
        batch('a', call('after', 'edit')),
        result('after'),
        end('a', 16)
      );
      const expected = Number(target.sessionId !== 'sess_unknown');
      assert.equal(r.failedDelegations, 1);
      assert.equal(r.withAdvisor, 0);
      assert.equal(r.roles.advisor, undefined);
      assert.equal(r.rows[0].writesAwaitingAdvice, expected);
      assert.equal(r.rows[0].shellHintsAwaitingAdvice, expected);
      if (r.details) assert.equal(r.details.agentTasks.terminal, 1);
    }
  }
});

test('only the matching terminal agent card settles a job at the time of the read', () => {
  for (const action of ['read', 'status']) {
    const replay = (content, task_id = 'job', toolKind = 'normal', late = false) =>
      detailed(
        user('a'),
        run('a', 10),
        batch('a', spawn('s', 'advisor', 'plan')),
        result('s', { agentTaskIds: ['job'] }),
        batch('a', call('v', 'agent', { action, task_id })),
        result('v', { content, toolKind, agentTaskIds: [] }),
        batch('a', call('e', 'edit'), call('h', 'shell', { command: 'git apply patch' })),
        result('e'),
        result('h'),
        ...(late ? [notify('a', 'agent', 'job', 'completed')] : []),
        end('a', 19)
      );
    const card = 'agent task: job\r\nstatus: completed\r\ntype: spawn\r\ntarget: plan\r\n\r\nreport';
    for (const r of [
      replay(card),
      replay(card, 'job', 'normal', true),
      replay(card.replace('completed', 'failed')),
      replay(card.replace('completed', 'cancelled')),
    ]) {
      assert.equal(r.details.agentTasks.terminal, 1);
      assert.equal(r.rows[0].writesAwaitingAdvice, 0);
      assert.equal(r.rows[0].shellHintsAwaitingAdvice, 0);
    }
    for (const r of [
      replay(card, 'another'),
      replay(card.replace('job', 'other')),
      replay(card, 'job', 'error'),
      replay(`agent task: job\nstatus: running\n\n${card}`),
      replay('agent task: job\ntype: spawn\nstatus: completed'),
    ]) {
      assert.equal(r.details.agentTasks.terminal, 0);
      assert.equal(r.rows[0].writesAwaitingAdvice, 1);
    }
  }
});

test('an already finished start card settles only its own structured job', () => {
  for (const printed of ['first', 'unrelated']) {
    const r = detailed(
      user('a'),
      run('a', 10),
      batch('a', spawn('s', 'advisor', 'plan')),
      result('s', { agentTaskIds: ['first', 'second'], content: `agent task: ${printed}\nstatus: completed` }),
      notify('a', 'agent', 'second', 'failed'),
      batch('a', call('e', 'edit')),
      result('e'),
      end('a', 12)
    );
    assert.equal(r.details.agentTasks.terminal, printed === 'first' ? 2 : 1);
    assert.equal(r.rows[0].writesAwaitingAdvice, Number(printed !== 'first'));
  }
});

test('a failed dispatch cannot invent a job from text or hide a recorded start', () => {
  const r = detailed(
    user('a'),
    run('a', 10),
    batch('a', spawn('a', 'worker', 'x'), spawn('b', 'worker', 'y')),
    result('a', { toolKind: 'error', content: 'agent task: fabricated' }),
    result('b', { toolKind: 'error', agentTaskIds: ['real'] }),
    notify('a', 'agent', 'real', 'failed'),
    end('a', 20)
  );
  assert.equal(r.failedDelegations, 2);
  assert.equal(r.withWorker, 0);
  assert.equal(r.details.agentTasks.started, 1);
  assert.equal(r.details.agentTasks.terminal, 1);
});

test('bounds select requests and runs, carry tag and token state, and exclude automation as a new request', () => {
  const r = measure(
    user('a'),
    run('a', 1),
    batch('a', spawn('x', 'reviewer', 'private'), spawn('err', 'worker', 'lost')),
    result('err', { toolKind: 'error' }),
    result('x'),
    tokens(9),
    end('a', 3),
    user('b'),
    run('b', 10),
    batch('b', call('e', 'edit'), send('y', 'private')),
    result('y'),
    result('e'),
    tokens(12),
    end('b', 15),
    notify('c', 'agent', 'abc', 'completed'),
    run('c', 20),
    batch('c', send('z', 'private')),
    result('z'),
    tokens(14),
    end('c', 22),
    user('d'),
    run('d', 40),
    batch('d', spawn('w', 'worker', 'other')),
    result('w'),
    end('d', 42)
  );
  assert.equal(r.requests, 1);
  assert.equal(r.roles.lead.completed, 2);
  assert.equal(r.roles.reviewer.send, 2);
  assert.equal(r.roles.reviewer.spawn, 0);
  assert.equal(r.failedDelegations, 0);
  assert.equal(r.reviewOnly, 1);
  assert.equal(r.repeatedReview, 1);
  assert.equal(r.rows[0].editsBeforeReview, 1);
  assert.equal(r.rows[0].elapsedMs, 7);
  assert.equal(r.rows[0].output, 10);
  assert.equal(r.rows[0].uncachedInput, 5);
  assert(!JSON.stringify(r).includes('private'));
});

test('a queued user prompt opens the same request as an immediate start, unlike steering or a wake', () => {
  const queued = (turn, typed) => item(turn, 'user', { meta: { transcript: { fromQueue: true, typed } } });
  const replay = (second) =>
    measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('w', 'worker', 'impl')),
      result('w'),
      item('a', 'user', { meta: { source: 'steering', transcript: { typed: true } } }),
      end('a', 14),
      second,
      run('b', 20),
      batch('b', spawn('r', 'reviewer', 'read')),
      result('r'),
      end('b', 22),
      notify('c', 'agent', 'review', 'completed'),
      run('c', 25),
      end('c', 27)
    );
  const r = replay(queued('b', true));
  assert.equal(r.requests, 2);
  assert.equal(r.reviewOnly, 1);
  assert.deepEqual(
    r.rows.map((row) => row.runs),
    [1, 2]
  );
  assert.deepEqual(r, replay(user('b')));
  assert.equal(replay(queued('b', false)).requests, 1);
  assert.equal(measure(queued('a', true), run('a', 1), end('a', 5), queued('b', true), run('b', 10)).requests, 1);
});

test('same-tag spawn inherits the previous role across windows without changing the action counts', () => {
  const replay = (agent) =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('r', 'reviewer', 'Read')),
      result('r'),
      end('a', 4),
      user('b'),
      run('b', 10),
      batch('b', spawn('reuse', agent, 'Read')),
      result('reuse', { content: 'agent task: t2\nstatus: running\ntype: send\nreused: true\ntarget: Read sess_1' }),
      batch('b', send('s', 'Read')),
      result('s'),
      end('b', 15)
    );
  const explicit = replay('reviewer');
  assert.equal(explicit.rows[0].reviews, 2);
  assert.equal(explicit.roles.reviewer.spawn, 1);
  assert.equal(explicit.roles.reviewer.send, 1);
  for (const agent of [undefined, '  ', 'review', ' REVIEW ']) assert.deepEqual(replay(agent), explicit);
});

test('role normalization agrees for dispatches and child runs and keeps custom ids private', () => {
  for (const [name, role] of [
    ['review', 'reviewer'],
    ['heavy', 'heavy-worker'],
    ['HeavyWorker', 'heavy-worker'],
    [' FRONT _ Worker ', 'front-worker'],
    ['senior_worker_2', 'senior-worker-2'],
    ['Advanced Worker 2', 'advanced-worker-2'],
    [' ADVISOR ', 'advisor'],
    ['private-role', 'other'],
  ]) {
    const report = sample();
    measureSession(
      report,
      [
        header(),
        user('a'),
        run('a', 10),
        batch('a', spawn('x', name, 't')),
        result('x', { content: 'agent task: t1' }),
        end('a', 15),
      ],
      10,
      40
    );
    measureSession(report, [header(name), run('b', 11), end('b', 14)], 10, 40);
    const r = summarize(report);
    assert.equal(r.roles[role]?.spawn, 1, name);
    assert.equal(r.roles[role].completed, 1);
    assert.equal(r.implementationRuns, Number(role.endsWith('worker') || role.endsWith('worker-2')));
    assert(!JSON.stringify(r).includes('private-role'));
  }
});

test('resolve generated tags and supported action forms without guessing roles from tag names', () => {
  const r = measure(
    user('a'),
    run('a', 10),
    batch('a', call('x', 'agent', { agent: 'review', prompt: 'private' })),
    result('x', { content: 'agent task: t1\nstatus: running\ntype: spawn\ntarget: reviewer1' }),
    batch('a', call('y', 'agent', { type: 'send', tag: ' reviewer1 ' })),
    result('y'),
    batch('a', call('c', 'agent', { action: 'cancel', tag: 'reviewer1' })),
    result('c', { content: 'agent close: ok\ntag: reviewer1' }),
    batch('a', send('z', 'reviewer1')),
    result('z'),
    batch('a', send('q', 'reviewer2')),
    result('q'),
    end('a', 20)
  );
  assert.equal(r.rows[0].reviews, 2);
  assert.equal(r.reviewerReuse, 1);
  assert.equal(r.rows[0].other, 2);
});

test('a queued acknowledgement identifies its agent but a quoted target in a report cannot bind a tag', () => {
  const r = measure(
    user('a'),
    run('a', 10),
    batch('a', call('q', 'agent', { action: 'send', sessionId: 'sess_1' })),
    result('q', { content: 'agent message queued\ntarget: read sess_1\nagent: reviewer\nqueueDepth: 1' }),
    batch('a', send('s', 'read')),
    result('s'),
    batch('a', spawn('w', 'worker')),
    result('w', { content: 'agent task: t\nstatus: completed\n\ntarget: read sess_2' }),
    batch('a', send('t', 'read')),
    result('t'),
    end('a', 20)
  );
  assert.equal(r.roles.reviewer.send, 3);
  assert.equal(r.roles.worker.spawn, 1);
  assert(!JSON.stringify(r).includes('sess_1'));
});

test('aggregate cleanup leaves surviving reviewer tags usable until a new spawn replaces them', () => {
  for (const removed of [0, 1]) {
    const r = measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('r', 'reviewer', 'read')),
      result('r'),
      batch('a', call('c', 'agent', { action: 'cleanup' })),
      result('c', { content: JSON.stringify({ agentsClosed: removed, tagsRemoved: removed, workers: 1 }) }),
      batch('a', send('s', 'read')),
      result('s'),
      end('a', 15),
      user('b'),
      run('b', 20),
      batch('b', spawn('w', 'worker', 'read')),
      result('w'),
      batch('b', send('t', 'read')),
      result('t'),
      end('b', 25)
    );
    assert.equal(r.repeatedReview, 1);
    assert.equal(r.reviewerReuse, 1);
    assert.equal(r.reviewOnly, 1);
    assert.equal(r.roles.worker.send, 1);
  }
});

test('a session send resolves the whole target tag even when another agent owns its first word', () => {
  const replay = (target, initial = 'code review sess_read') =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('w', 'worker', 'code'), spawn('r', 'reviewer', 'code review')),
      result('w', { content: 'agent task: first\ntarget: code sess_worker' }),
      result('r', { content: `agent task: second\ntarget: ${initial}` }),
      end('a', 5),
      user('b'),
      run('b', 10),
      batch('b', call('s', 'agent', { action: 'send', ...target })),
      result('s', { content: 'agent task: followup\r\ntarget: code review sess_read' }),
      batch('b', call('t', 'agent', { action: 'send', sessionId: 'sess_read' })),
      result('t', { content: 'agent task: next\ntarget: - sess_read' }),
      end('b', 20)
    );
  const byTag = replay({ tag: 'code review' });
  assert.deepEqual(replay({ sessionId: 'sess_read' }), byTag);
  assert.deepEqual(replay({ tag: 'code review' }, 'code review'), byTag);
  assert.equal(byTag.roles.reviewer.send, 2);
  assert.equal(byTag.reviewOnly, 1);
  assert(!JSON.stringify(byTag).includes('sess_read'));
});

test('only a confirmed tag close removes role attribution', () => {
  for (const status of ['ok', 'not closed']) {
    const r = measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('r', 'reviewer', 'read')),
      result('r'),
      batch('a', call('c', 'agent', { action: 'close', tag: 'read' })),
      result('c', { content: `agent close: ${status}\ntag: read` }),
      batch('a', send('s', 'read')),
      result('s'),
      end('a', 15)
    );
    assert.equal(r.reviewerReuse, Number(status === 'not closed'));
    assert.equal(r.rows[0].other, Number(status === 'ok'));
  }
});

test('confirmed closes release the tag but retain the session role across the lower bound', () => {
  const replay = (target, fields) =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('r', 'reviewer', 'code review')),
      result('r', { content: 'agent task: job\ntarget: code review sess_read' }),
      batch('a', call('c', 'agent', { action: 'cancel', ...target })),
      result('c', { content: `agent close: ok\n${fields}` }),
      end('a', 5),
      user('b'),
      run('b', 10),
      batch('b', send('s', 'code review')),
      result('s'),
      end('b', 15),
      user('c'),
      run('c', 16),
      batch('c', call('t', 'agent', { action: 'send', sessionId: 'sess_read' })),
      result('t', { content: 'agent task: next\ntarget: - sess_read' }),
      end('c', 20)
    );
  const closed = replay({ tag: 'code review' }, 'tag: code review');
  assert.equal(closed.rows[0].reviewerFollowups, 0);
  assert.equal(closed.rows[0].other, 1);
  assert.equal(closed.rows[1].reviewerFollowups, 1);
  assert.equal(closed.reviewerReuse, 1);
  assert.equal(closed.roles.reviewer.send, 1);
  assert.deepEqual(replay({ sessionId: 'sess_read' }, 'tag: code review\nsessionId: sess_read'), closed);
  assert.deepEqual(replay({ sessionId: 'sess_read' }, 'sessionId: sess_read'), closed);
  assert.deepEqual(replay({ task_id: 'job' }, 'tag: code review\ntask_id: job'), closed);
  assert.deepEqual(replay({ task_id: 'job' }, 'task_id: job'), closed);
});

test('a direct send to a released session never borrows or takes back its reassigned tag', () => {
  const replay = (reply, initialTarget) =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('r', 'reviewer', 'code review')),
      result('r', { content: `agent task: old\ntype: spawn\ntarget: ${initialTarget}` }),
      batch('a', call('c', 'agent', { action: 'close', tag: 'code review' })),
      result('c', { content: 'agent close: ok\ntag: code review\nsessionId: sess_old' }),
      batch('a', spawn('w', 'worker', 'code review')),
      result('w', { content: 'agent task: new\ntype: spawn\ntarget: code review sess_new' }),
      end('a', 5),
      user('b'),
      run('b', 10),
      batch('b', call('s', 'agent', { action: 'send', sessionId: 'sess_old' })),
      result('s', { content: reply }),
      end('b', 15),
      user('c'),
      run('c', 16),
      batch('c', send('t', 'code review')),
      result('t'),
      batch('c', call('again', 'agent', { action: 'close', sessionId: 'sess_old' })),
      result('again', { content: 'agent close: ok\ntag: code review\nsessionId: sess_old' }),
      batch('c', send('u', 'code review')),
      result('u'),
      end('c', 20)
    );
  const normal = 'agent task: next\ntype: send\ntarget: code review sess_old';
  const queued = 'agent message queued\ntarget: code review sess_old\nagent: reviewer\nqueueDepth: 1';
  const r = replay(normal, 'code review sess_old');
  assert.equal(r.rows[0].reviewerFollowups, 1);
  assert.equal(r.reviewOnly, 1);
  assert.equal(r.rows[1].workerCalls, 2);
  assert.equal(r.roles.worker.send, 2);
  assert.deepEqual(replay(queued, 'code review sess_old'), r);
  // A deferred spawn can first reveal its session ID in the close acknowledgement.
  assert.deepEqual(replay(normal, 'code review'), r);
  assert.deepEqual(replay(queued, 'code review'), r);
});

test('a direct send needs session evidence even if the current tag owner has no ID yet', () => {
  const replay = (target, selector, response) =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('w', 'worker', 'read')),
      result('w', { content: `agent task: w\ntype: spawn\ntarget: ${target}` }),
      end('a', 5),
      user('b'),
      run('b', 10),
      batch('b', call('s', 'agent', { action: 'send', ...selector })),
      result('s', { content: response }),
      batch('b', call('u', 'agent', { action: 'send', sessionId: 'sess_unknown' })),
      result('u', { content: 'agent task: u\ntarget: - sess_unknown' }),
      end('b', 15),
      user('c'),
      run('c', 20),
      batch('c', send('t', 'read')),
      result('t'),
      end('c', 25)
    );
  for (const target of ['read sess_worker', 'read']) {
    for (const selector of [{ sessionId: 'sess_unknown' }, { tag: 'sess_unknown' }]) {
      const r = replay(target, selector, 'agent task: s\ntarget: read sess_unknown');
      assert.equal(r.roles.other?.send, 2);
      assert.equal(r.roles.worker.send, 1);
      assert.equal(r.rows[0].firstWorkerCall, null);
      assert.equal(r.withWorker, 1);
      const q = replay(target, selector, 'agent message queued\ntarget: read sess_unknown\nagent: reviewer');
      assert.equal(q.roles.reviewer.send, 2);
      assert.equal(q.roles.worker.send, 1);
      assert.equal(q.reviewOnly, 1);
    }
  }
});

test('closing an unknown session or task cannot release a pending spawn with the same label', () => {
  for (const target of [{ sessionId: 'sess_old' }, { task_id: 'old' }]) {
    const r = measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('w', 'worker', 'read')),
      result('w', { content: 'agent task: new\ntype: spawn\ntarget: read' }),
      batch('a', call('c', 'agent', { action: 'close', ...target })),
      result('c', {
        content: `agent close: ok\ntag: read\nsessionId: sess_old${target.task_id ? '\ntask_id: old' : ''}`,
      }),
      batch('a', send('s', 'read')),
      result('s', { content: 'agent task: s\ntype: send\ntarget: read sess_new' }),
      end('a', 20)
    );
    assert.equal(r.roles.worker.send, 1);
  }
});

test('late closes cannot release a replacement with the same tag and role', () => {
  const r = measure(
    user('a'),
    run('a', 10),
    batch('a', spawn('r', 'reviewer', 'read')),
    result('r', { content: 'agent task: old\ntype: spawn\ntarget: read sess_old' }),
    batch('a', call('c', 'agent', { action: 'close', task_id: 'old' }), spawn('n', 'reviewer', 'read')),
    result('n', { content: 'agent task: new\ntype: spawn\ntarget: read' }),
    result('c', { content: 'agent close: ok\ntag: read\nsessionId: sess_old\ntask_id: old' }),
    batch('a', send('s', 'read')),
    result('s', { content: 'agent task: followup\ntype: send\ntarget: read sess_new' }),
    end('a', 20)
  );
  assert.equal(r.roles.reviewer.send, 1);
  assert.equal(r.reviewerReuse, 1);
});

test('provider attempts neither settle the run nor cut off its token deltas', () => {
  for (const phase of ['completed', 'interrupted', 'failed']) {
    const r = measure(user('a'), run('a', 10), run('a', 12, 'attempt'), tokens(4), run('a', 20, phase), tokens(9));
    for (const stats of [r.roles.lead, r.rows[0]]) {
      assert.equal(stats.elapsedMs, 10);
      assert.equal(stats.uncachedInput, 4);
      assert.equal(stats.output, 8);
    }
    assert.equal(r.roles.lead.completed, Number(phase === 'completed'));
    assert.equal(r.roles.lead.interrupted, Number(phase === 'interrupted'));
  }
});

test('advice survives the lower bound without importing earlier dispatches or resolved tasks', () => {
  const r = measure(
    user('a'),
    run('a', 1),
    batch('a', spawn('q', 'advisor', 'ask')),
    result('q', { content: 'agent task: q1' }),
    end('a', 3),
    user('b'),
    run('b', 10),
    batch('b', call('e', 'edit')),
    result('e'),
    notify('b', 'agent', 'q1', 'completed'),
    batch('b', call('w', 'write')),
    result('w'),
    end('b', 14)
  );
  assert.equal(r.requests, 1);
  assert.equal(r.withAdvisor, 0);
  assert.equal(r.roles.advisor, undefined);
  assert.equal(r.rows[0].writesAwaitingAdvice, 1);
  assert.equal(r.rows[0].edits, 2);
});

test('an owner close can settle advice silently and must leave other advice pending', () => {
  const replay = (target, status) =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('p', 'advisor', 'plan'), spawn('q', 'advisor', 'check')),
      result('p', { content: 'agent task: one\ntarget: plan sess_plan' }),
      result('q', { content: 'agent task: two\ntarget: check sess_check' }),
      batch('a', call('c', 'agent', { action: 'cancel', ...target })),
      result('c', { content: `agent close: ${status}\ntag: plan\nsessionId: sess_plan` }),
      end('a', 5),
      user('b'),
      run('b', 10),
      batch('b', call('e', 'edit')),
      result('e'),
      notify('b', 'agent', 'two', 'completed'),
      batch('b', call('w', 'write'), call('s', 'shell', { command: 'git apply patch' })),
      result('w'),
      result('s'),
      end('b', 20)
    ).rows[0];
  for (const target of [{ tag: 'plan' }, { sessionId: 'sess_plan' }, { task_id: 'one' }]) {
    const closed = replay(target, 'ok');
    assert.equal(closed.writesAwaitingAdvice, 1);
    assert.equal(closed.shellHintsAwaitingAdvice, 0);
    const open = replay(target, 'not closed');
    assert.equal(open.writesAwaitingAdvice, 2);
    assert.equal(open.shellHintsAwaitingAdvice, 1);
  }
});

test('a confirmed task ID settles deferred advice even after a queued send identified the session separately', () => {
  const replay = (status, taskLine, target = { task_id: 'one' }) =>
    measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('p', 'advisor', 'plan'), spawn('q', 'advisor', 'check')),
      result('p', { content: 'agent task: one\ntype: spawn\ntarget: plan' }),
      result('q', { content: 'agent task: two\ntype: spawn\ntarget: check' }),
      batch('a', call('s', 'agent', { action: 'send', sessionId: 'sess_plan' })),
      result('s', { content: 'agent message queued\ntarget: plan sess_plan\nagent: advisor\nqueueDepth: 1' }),
      batch('a', call('c', 'agent', { action: 'close', ...target })),
      result('c', { content: `agent close: ${status}\ntag: plan\nsessionId: sess_plan${taskLine}` }),
      batch('a', call('e', 'edit')),
      result('e'),
      notify('a', 'agent', 'two', 'completed'),
      batch('a', call('w', 'write'), call('h', 'shell', { command: 'git apply patch' })),
      result('w'),
      result('h'),
      end('a', 20)
    ).rows[0];
  const closed = replay('ok', '\ntask_id: one');
  assert.equal(closed.writesAwaitingAdvice, 1);
  assert.equal(closed.shellHintsAwaitingAdvice, 0);
  const open = replay('not closed', '\ntask_id: one');
  assert.equal(open.writesAwaitingAdvice, 2);
  assert.equal(open.shellHintsAwaitingAdvice, 1);
  // A session close can succeed even when the supplied task wasn't found.
  assert.deepEqual(replay('ok', '', { sessionId: 'sess_plan', task_id: 'one' }), open);
});

test('a tag close settles both deferred and session advice without waiting for a notice', () => {
  const replay = (status, followup) =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('p', 'advisor', 'plan')),
      result('p', { content: 'agent task: one\ntype: spawn\ntarget: plan' }),
      batch('a', call('q', 'agent', { action: 'send', sessionId: 'sess_plan' })),
      result('q', { content: 'agent message queued\ntarget: plan sess_plan\nagent: advisor\nqueueDepth: 1' }),
      ...followup,
      batch('a', call('c', 'agent', { action: 'close', tag: 'plan' })),
      result('c', { content: `agent close: ${status}\ntag: plan\nsessionId: sess_plan` }),
      end('a', 5),
      user('b'),
      run('b', 10),
      batch('b', call('e', 'edit'), call('w', 'write'), call('s', 'shell', { command: 'git apply patch' })),
      result('e'),
      result('w'),
      result('s'),
      batch('b', send('t', 'plan')),
      result('t'),
      end('b', 20)
    ).rows[0];
  for (const followup of [
    [],
    [
      batch('a', send('f', 'plan')),
      result('f', { content: 'agent message queued\ntarget: plan sess_plan\nagent: advisor\nqueueDepth: 2' }),
    ],
    [
      batch('a', call('f', 'agent', { action: 'send', sessionId: 'sess_plan' })),
      result('f', { content: 'agent task: next\ntype: send\ntarget: plan sess_plan' }),
    ],
  ]) {
    const closed = replay('ok', followup);
    assert.equal(closed.edits, 2);
    assert.equal(closed.shellWriteHints, 1);
    assert.equal(closed.writesAwaitingAdvice, 0);
    assert.equal(closed.shellHintsAwaitingAdvice, 0);
    assert.equal(closed.other, 1);
    const open = replay('not closed', followup);
    assert.equal(open.writesAwaitingAdvice, 2);
    assert.equal(open.shellHintsAwaitingAdvice, 1);
    assert.equal(open.advice, 1);
  }
});

test('the call_tool bridge counts each effective call once with the original result ID', () => {
  const replay = (wrap) =>
    measure(
      user('a'),
      run('a', 10),
      batch('a', wrap(spawn('p', 'advisor', 'plan')), wrap(spawn('err', 'worker', 'w'))),
      result('p', { content: 'agent task: job\ntype: spawn\ntarget: plan' }),
      result('err', { toolKind: 'error' }),
      batch('a', wrap(call('e', 'edit')), wrap(call('h', 'shell', { command: 'git apply patch' }))),
      result('e'),
      result('h'),
      batch('a', wrap(send('s', 'plan'))),
      result('s', { content: 'agent message queued\ntarget: plan sess_plan\nagent: advisor\nqueueDepth: 1' }),
      batch('a', wrap(call('c', 'agent', { action: 'close', sessionId: 'sess_plan' }))),
      result('c', { content: 'agent close: ok\ntag: plan\nsessionId: sess_plan' }),
      batch('a', wrap(call('w', 'write'))),
      result('w'),
      end('a', 20)
    );
  const direct = replay((c) => c);
  const bridge = ({ id, name, arguments: args }) => call(id, 'call_tool', { name, arguments: args });
  assert.equal(direct.roles.advisor.spawn, 1);
  assert.equal(direct.roles.advisor.send, 1);
  assert.equal(direct.rows[0].writesAwaitingAdvice, 1);
  assert.equal(direct.rows[0].shellHintsAwaitingAdvice, 1);
  assert.equal(direct.failedDelegations, 1);
  assert.equal(direct.rows[0].tools, 7);
  assert.deepEqual(replay(bridge), direct);
  assert.deepEqual(
    replay((c) => (c.name === 'agent' ? bridge(c) : c)),
    direct
  );
  const invalid = replay((c) => bridge(bridge(c)));
  assert.equal(invalid.withAdvisor, 0);
  assert.equal(invalid.failedDelegations, 0);
});

test('an unsuccessful close does not split the new assignment inside a batch', () => {
  for (const refusal of [{ toolKind: 'error' }, { content: 'agent close: not closed\ntag: plan' }]) {
    const r = measure(
      user('a'),
      run('a', 10),
      batch(
        'a',
        spawn('p', 'advisor', 'plan'),
        call('c', 'agent', { action: 'close', tag: 'plan' }),
        send('s', 'plan')
      ),
      result('p', { content: 'agent task: job\ntype: spawn\ntarget: plan' }),
      result('c', refusal),
      result('s', { content: 'agent message queued\ntarget: plan sess_plan\nagent: advisor\nqueueDepth: 1' }),
      batch('a', call('e', 'edit')),
      result('e'),
      batch('a', call('f', 'agent', { action: 'close', sessionId: 'sess_plan' })),
      result('f', { content: 'agent close: ok\ntag: plan\nsessionId: sess_plan' }),
      batch('a', call('w', 'write'), call('h', 'shell', { command: 'git apply patch' })),
      result('w'),
      result('h'),
      end('a', 20)
    );
    assert.equal(r.rows[0].writesAwaitingAdvice, 1);
    assert.equal(r.rows[0].shellHintsAwaitingAdvice, 0);
  }
});

test('a new tag in one batch links spawn and send receipts in either order', () => {
  for (const next of [send('s', 'plan'), spawn('s', 'advisor', 'plan')]) {
    for (const reverse of [false, true]) {
      for (const status of ['ok', 'not closed']) {
        const replies = [
          result('p', { content: 'agent task: job\nstatus: running\ntype: spawn\ntarget: plan' }),
          result('s', { content: 'agent message queued\ntarget: plan sess_plan\nagent: advisor\nqueueDepth: 1' }),
        ];
        const r = measure(
          user('a'),
          run('a', 10),
          batch('a', spawn('p', 'advisor', 'plan'), next),
          ...(reverse ? replies.reverse() : replies),
          batch('a', call('c', 'agent', { action: 'close', sessionId: 'sess_plan' })),
          result('c', { content: `agent close: ${status}\ntag: plan\nsessionId: sess_plan` }),
          batch('a', call('e', 'edit'), call('h', 'shell', { command: 'git apply patch' })),
          result('e'),
          result('h'),
          end('a', 20)
        );
        assert.equal(r.rows[0].advice, 2);
        assert.equal(r.rows[0].writesAwaitingAdvice, Number(status !== 'ok'));
        assert.equal(r.rows[0].shellHintsAwaitingAdvice, Number(status !== 'ok'));
      }
    }
  }
});

test('a replacement in the closing batch owns later sends regardless of receipt order', () => {
  const replay = (previous, order, selector, status) => {
    const replies = {
      close: result('c', { content: 'agent close: ok\ntag: plan\nsessionId: sess_old' }),
      spawn: result('p', { content: 'agent task: new\ntype: spawn\ntarget: plan' }),
      send: result('s', { content: 'agent message queued\ntarget: plan sess_new\nagent: advisor\nqueueDepth: 1' }),
    };
    return measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('old', previous, 'plan')),
      result('old', { content: 'agent task: old\ntype: spawn\ntarget: plan sess_old' }),
      batch(
        'a',
        call('c', 'agent', { action: 'close', ...selector }),
        spawn('p', 'advisor', 'plan'),
        send('s', 'plan')
      ),
      ...order.map((key) => replies[key]),
      batch('a', call('finish', 'agent', { action: 'close', sessionId: 'sess_new' })),
      result('finish', { content: `agent close: ${status}\ntag: plan\nsessionId: sess_new` }),
      batch('a', call('e', 'edit'), call('h', 'shell', { command: 'git apply patch' })),
      result('e'),
      result('h'),
      end('a', 20)
    ).rows[0];
  };
  for (const previous of ['worker', 'advisor']) {
    for (const selector of [{ tag: 'plan' }, { sessionId: 'sess_old' }, { task_id: 'old' }]) {
      for (const order of [
        ['close', 'spawn', 'send'],
        ['send', 'spawn', 'close'],
        ['spawn', 'close', 'send'],
        ['close', 'send', 'spawn'],
        ['send', 'close', 'spawn'],
        ['spawn', 'send', 'close'],
      ]) {
        for (const status of ['ok', 'not closed']) {
          const row = replay(previous, order, selector, status);
          assert.equal(row.advice, previous === 'advisor' ? 3 : 2);
          assert.equal(row.writesAwaitingAdvice, Number(status !== 'ok'));
          assert.equal(row.shellHintsAwaitingAdvice, Number(status !== 'ok'));
        }
      }
    }
  }
});

test('a reused spawn before an ID close cannot absorb a fresh assignment in the same batch', () => {
  for (const selector of [{ sessionId: 'sess_old' }, { task_id: 'old' }, { tag: 'plan' }]) {
    for (const order of [
      [0, 1, 2, 3],
      [3, 2, 1, 0],
      [1, 2, 3, 0],
    ]) {
      const replies = [
        result('reuse', {
          content: 'agent message queued\nreused: true\ntarget: plan sess_old\nagent: advisor\nqueueDepth: 1',
        }),
        result('c', {
          content: `agent close: ok\ntag: plan\nsessionId: sess_old${selector.task_id ? '\ntask_id: old' : ''}`,
        }),
        result('fresh', { content: 'agent task: new\ntype: spawn\ntarget: plan' }),
        result('send', { content: 'agent message queued\ntarget: plan sess_new\nagent: advisor\nqueueDepth: 1' }),
      ];
      const r = measure(
        user('a'),
        run('a', 10),
        batch('a', spawn('old', 'advisor', 'plan')),
        result('old', { content: 'agent task: old\ntype: spawn\ntarget: plan sess_old' }),
        batch(
          'a',
          spawn('reuse', 'advisor', 'plan'),
          call('c', 'agent', { action: 'close', ...selector }),
          spawn('fresh', 'advisor', 'plan'),
          send('send', 'plan')
        ),
        ...order.map((i) => replies[i]),
        batch('a', call('e', 'edit')),
        result('e'),
        batch('a', call('finish', 'agent', { action: 'close', sessionId: 'sess_new' })),
        result('finish', { content: 'agent close: ok\ntag: plan\nsessionId: sess_new' }),
        batch('a', call('w', 'write'), call('s', 'shell', { command: 'git apply patch' })),
        result('w'),
        result('s'),
        end('a', 20)
      );
      assert.equal(r.rows[0].writesAwaitingAdvice, 1);
      assert.equal(r.rows[0].shellHintsAwaitingAdvice, 0);
    }
  }
});

test('a send uses the requested role only when the core actually respawns the target', () => {
  for (const respawn of [false, true]) {
    const r = measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('old', 'worker', 'plan')),
      result('old', { content: 'agent task: old\ntype: spawn\ntarget: plan sess_old' }),
      batch('a', call('s', 'agent', { action: 'send', agent: 'advisor', tag: 'plan', message: 'advice' })),
      result('s', {
        content: respawn
          ? 'agent task: next\nstatus: running\ntype: spawn\nrespawned: true\ntarget: plan'
          : 'agent task: next\nstatus: running\ntype: send\ntarget: plan sess_old',
      }),
      batch('a', call('e', 'edit'), call('h', 'shell', { command: 'git apply patch' })),
      result('e'),
      result('h'),
      notify('a', 'agent', 'next', 'completed'),
      batch('a', call('w', 'write')),
      result('w'),
      end('a', 20)
    );
    assert.equal(r.roles.worker.send, Number(!respawn));
    assert.equal(r.roles.advisor?.send ?? 0, Number(respawn));
    assert.equal(r.rows[0].writesAwaitingAdvice, Number(respawn));
    assert.equal(r.rows[0].shellHintsAwaitingAdvice, Number(respawn));
  }
});

test('a tag close cancels earlier deferred jobs without claiming their tag or settling a replacement', () => {
  for (const replay of [measure, detailed]) {
    for (const includeCard of [true, false]) {
      const runCase = (target) =>
        replay(
          user('a'),
          run('a', 10),
          batch('a', spawn('p', 'advisor', 'plan')),
          result('p', { toolKind: 'error', agentTaskIds: ['old'] }),
          ...(includeCard
            ? [
                batch('a', call('v', 'agent', { action: 'status', task_id: 'old' })),
                result('v', { content: 'agent task: old\nstatus: running\ntype: spawn\ntarget: plan\nagent: advisor' }),
              ]
            : []),
          batch('a', call('end', 'agent', { action: 'close', ...target }), spawn('q', 'advisor', 'plan')),
          result('q', { content: 'agent task: next\ntype: spawn\ntarget: plan' }),
          result('end', { content: 'agent close: ok\ntag: plan\nsessionId: sess_new' }),
          batch('a', call('e', 'edit')),
          result('e'),
          notify('a', 'agent', 'next', 'completed'),
          batch('a', call('w', 'write'), call('h', 'shell', { command: 'git apply patch' })),
          result('w'),
          result('h'),
          end('a', 18)
        );
      const closed = runCase({ tag: 'plan' });
      assert.equal(closed.failedDelegations, 1);
      assert.equal(closed.roles.advisor.spawn, 1);
      assert.equal(closed.rows[0].writesAwaitingAdvice, 1);
      assert.equal(closed.rows[0].shellHintsAwaitingAdvice, 0);
      assert.equal(runCase({ sessionId: 'sess_new' }).rows[0].writesAwaitingAdvice, 2);
    }
  }
});

test('a later card can link a deferred start to an earlier session close without another terminal', () => {
  for (const session of ['sess_closed', 'sess_other']) {
    const r = detailed(
      user('a'),
      run('a', 10),
      batch('a', spawn('s', 'advisor', 'plan')),
      result('s', { toolKind: 'error', agentTaskIds: ['deferred'] }),
      batch('a', call('c', 'agent', { action: 'close', sessionId: 'sess_closed' })),
      result('c', { content: 'agent close: ok\ntag: plan\nsessionId: sess_closed' }),
      batch('a', call('v', 'agent', { action: 'read', task_id: 'deferred' })),
      result('v', {
        content: `agent task: deferred\nstatus: running\ntype: spawn\ntarget: plan ${session}\nagent: advisor`,
      }),
      batch('a', call('e', 'write')),
      result('e'),
      end('a', 17)
    );
    assert.equal(r.rows[0].writesAwaitingAdvice, Number(session !== 'sess_closed'));
    assert.equal(r.details.agentTasks.terminal, 0);
  }
});

test('a fresh job with the same role still belongs to its newly confirmed session', () => {
  const card = 'agent task: next\nstatus: running\ntype: spawn\nrespawned: true\ntarget: plan sess_new\nagent: advisor';
  for (const action of ['spawn', 'send']) {
    for (const view of ['read', 'status']) {
      for (const response of [{ toolKind: 'error' }, { content: 'agent task: next\nstatus: running' }]) {
        const r = detailed(
          user('a'),
          run('a', 10),
          batch('a', spawn('old', 'advisor', 'plan')),
          result('old', { content: 'agent task: first\ntype: spawn\ntarget: plan sess_old' }),
          notify('a', 'agent', 'first', 'completed'),
          batch('a', call('s', 'agent', { action, agent: 'advisor', tag: 'plan', message: 'work' })),
          result('s', { ...response, agentTaskIds: ['next'] }),
          ...(view === 'status'
            ? [
                batch('a', call('old-close', 'agent', { action: 'close', sessionId: 'sess_old' })),
                result('old-close', { content: 'agent close: ok\nsessionId: sess_old' }),
              ]
            : []),
          batch('a', call('v', 'agent', { action: view, task_id: 'next' })),
          result('v', { content: card }),
          batch('a', call('active', 'edit')),
          result('active'),
          batch('a', call('close', 'agent', { action: 'close', sessionId: 'sess_new' })),
          result('close', { content: 'agent close: ok\nsessionId: sess_new' }),
          batch('a', call('e', 'write'), call('h', 'shell', { command: 'git apply patch' })),
          result('e'),
          result('h'),
          end('a', 19)
        );
        assert.equal(r.failedDelegations, Number(!!response.toolKind));
        assert.equal(r.rows[0].writesAwaitingAdvice, 1);
        assert.equal(r.rows[0].shellHintsAwaitingAdvice, 0);
        assert.equal(r.details.agentTasks.terminal, 1);
      }
    }
  }
});

test('a unique task read supersedes an old tag collision until a new candidate appears', () => {
  const tag = 'bpzv7sn';
  const replay = (...after) =>
    detailed(
      user('old'),
      run('old', 1),
      batch('old', spawn('old', 'worker', tag)),
      result('old', { agentTaskIds: ['old-job'] }),
      batch('old', call('end', 'agent', { action: 'close', tag })),
      result('end', { content: 'agent close: ok\nsessionId: sess_old\ntask_id: old-job' }),
      end('old', 4),
      user('a'),
      run('a', 10),
      batch('a', call('gone', 'agent', { action: 'status', task_id: 'old-job' })),
      result('gone', { toolKind: 'error', content: 'Error: agent read/status: task "old-job" not found' }),
      batch('a', call('same', 'shell', { command: 'npm test' })),
      result('same', { toolMeta: { executionId: 'task-same' } }),
      batch('a', call('read', 'task', { action: 'read', task_id: tag })),
      result('read', { toolMeta: { code: 'task-view', executionId: 'task-same' } }),
      ...after,
      batch(
        'a',
        call('c', 'task', { action: 'cancel', task_id: tag, output: 'tail' }),
        call('next', 'shell', { command: 'npm test' })
      ),
      result('c', { toolKind: 'error' }),
      result('next'),
      notify('a', 'shell', 'task-same', 'cancelled'),
      end('a', 19)
    ).details.testCancellations;
  assert.deepEqual(replay(), { requests: 1, confirmed: 1, followedByTest: 1, sameBatch: 1, sameCommand: 1 });
  const bySession = (label, session) =>
    replay(
      batch('a', call('s', 'agent', { action: 'send', sessionId: 'sess_worker' })),
      result('s', { toolKind: 'error', agentTaskIds: ['sent'] }),
      batch('a', call('view', 'agent', { action: 'status', task_id: 'sent' })),
      result('view', {
        content: `agent task: sent\nstatus: running\ntype: send\ntarget: ${label} ${session}\nagent: worker`,
      })
    ).requests;
  assert.equal(bySession(tag, 'sess_worker'), 0);
  assert.equal(bySession(tag, 'sess_unrelated'), 1);
  assert.equal(bySession('other', 'sess_worker'), 1);
  assert.equal(
    replay(batch('a', spawn('new', 'worker', tag)), result('new', { agentTaskIds: ['new-job'] })).requests,
    0
  );
  assert.equal(
    replay(batch('a', spawn('new', 'worker', 'elsewhere')), result('new', { agentTaskIds: ['new-job'] })).requests,
    1
  );
  assert.equal(
    replay(
      batch('a', call('v', 'task', { action: 'read', task_id: tag })),
      result('v', { toolKind: 'error', content: 'Error: "bpzv7sn" names more than one task: one, two.' })
    ).requests,
    0
  );
});

test('a respawn card corrects only its provisional job after a failed tag send', () => {
  for (const prior of ['worker', 'advisor']) {
    const agent = prior === 'advisor' ? 'worker' : 'advisor';
    for (const action of ['read', 'status']) {
      const replay = (card, before = [], response = { toolKind: 'error' }) =>
        detailed(
          user('a'),
          run('a', 10),
          batch('a', spawn('old', prior, 'plan')),
          result('old', { content: 'agent task: first\ntype: spawn\ntarget: plan sess_old' }),
          notify('a', 'agent', 'first', 'completed'),
          batch('a', call('s', 'agent', { action: 'send', agent, tag: 'plan', message: 'work' })),
          result('s', { ...response, agentTaskIds: ['next'] }),
          ...before,
          batch('a', call('v', 'agent', { action, task_id: 'next' })),
          result('v', { content: card }),
          batch('a', call('e', 'write'), call('h', 'shell', { command: 'git apply patch' })),
          result('e'),
          result('h'),
          notify('a', 'agent', 'next', 'completed'),
          batch('a', call('old-again', 'agent', { action: 'send', sessionId: 'sess_old' })),
          result('old-again'),
          end('a', 19)
        );
      const card = `agent task: next\nstatus: running\ntype: spawn\nrespawned: true\ntarget: plan sess_new\nagent: ${agent}`;
      const r = replay(card);
      const close = (sessionId) => [
        batch('a', call('c', 'agent', { action: 'close', sessionId })),
        result('c', { content: `agent close: ok\nsessionId: ${sessionId}` }),
      ];
      const afterOldClose = replay(card, close('sess_old'));
      assert.equal(afterOldClose.rows[0].writesAwaitingAdvice, Number(agent === 'advisor'));
      assert.equal(afterOldClose.rows[0].shellHintsAwaitingAdvice, Number(agent === 'advisor'));
      assert.equal(replay(card, close('sess_new')).rows[0].writesAwaitingAdvice, 0);
      assert.equal(r.failedDelegations, 1);
      assert.equal(r.roles[prior].send, 1);
      assert.equal(r.roles[agent], undefined);
      assert.equal(r.details.agentTasks.terminal, 2);
      assert.equal(r.rows[0].writesAwaitingAdvice, Number(agent === 'advisor'));
      assert.equal(r.rows[0].shellHintsAwaitingAdvice, Number(agent === 'advisor'));
      const partial = replay(card, [], { content: 'agent task: next\nstatus: running' });
      assert.equal(partial.failedDelegations, 0);
      assert.equal(partial.rows[0].writesAwaitingAdvice, Number(agent === 'advisor'));
      for (const stale of [
        card.replace('next', 'other'),
        card.replace('plan ', 'other '),
        card.replace('sess_new', 'sess_old'),
        card.replace('respawned: true', '\nrespawned: true'),
      ]) {
        assert.equal(replay(stale).rows[0].writesAwaitingAdvice, Number(prior === 'advisor'));
      }
      assert.equal(replay(card, [notify('a', 'agent', 'next', 'completed')]).rows[0].writesAwaitingAdvice, 0);
      assert.equal(
        replay(card, [
          batch('a', call('c', 'agent', { action: 'close', task_id: 'next' })),
          result('c', { content: 'agent close: ok\ntask_id: next' }),
        ]).rows[0].writesAwaitingAdvice,
        0
      );
    }
  }
});

test('closing an unconfirmed task by ID cannot retire another assignment sharing the tag', () => {
  const r = detailed(
    user('a'),
    run('a', 10),
    batch('a', spawn('old', 'advisor', 'plan')),
    result('old', { content: 'agent task: first\ntype: spawn\ntarget: plan sess_old' }),
    batch('a', send('s', 'plan')),
    result('s', { toolKind: 'error', agentTaskIds: ['next'] }),
    batch('a', call('close', 'agent', { action: 'close', task_id: 'next' })),
    result('close', { content: 'agent close: ok\ntask_id: next' }),
    batch('a', call('e', 'edit')),
    result('e'),
    notify('a', 'agent', 'first', 'completed'),
    batch('a', call('after', 'edit')),
    result('after'),
    end('a', 20)
  );
  assert.equal(r.rows[0].writesAwaitingAdvice, 1);
  assert.equal(r.details.agentTasks.terminal, 1);
});

test('failed close and refused replacement leave the original tag usable', () => {
  const r = measure(
    user('a'),
    run('a', 10),
    batch('a', spawn('old', 'worker', 'plan')),
    result('old', { content: 'agent task: old\ntype: spawn\ntarget: plan sess_old' }),
    batch('a', call('c', 'agent', { action: 'close', tag: 'plan' }), spawn('p', 'advisor', 'plan'), send('s', 'plan')),
    result('c', { content: 'agent close: not closed\ntag: plan\nsessionId: sess_old' }),
    result('p', { toolKind: 'error' }),
    result('s', { content: 'agent task: next\ntype: send\ntarget: plan sess_old' }),
    batch('a', send('t', 'plan')),
    result('t'),
    end('a', 20)
  );
  assert.equal(r.roles.worker.send, 2);
  assert.equal(r.roles.advisor, undefined);
  assert.equal(r.failedDelegations, 1);
});

test('a refused replacement cannot detach the original deferred advice from a queued follow-up', () => {
  for (const reverse of [false, true]) {
    const results = [
      result('p', { toolKind: 'error' }),
      result('s', { content: 'agent message queued\ntarget: plan sess_old\nagent: advisor\nqueueDepth: 1' }),
    ];
    const r = measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('old', 'advisor', 'plan')),
      result('old', { content: 'agent task: old\ntype: spawn\ntarget: plan' }),
      batch('a', call('c', 'agent', { action: 'close', tag: 'plan' }), spawn('p', 'worker', 'plan'), send('s', 'plan')),
      result('c', { content: 'agent close: not closed\ntag: plan\nsessionId: sess_old' }),
      ...(reverse ? results.reverse() : results),
      batch('a', call('f', 'agent', { action: 'close', sessionId: 'sess_old' })),
      result('f', { content: 'agent close: ok\ntag: plan\nsessionId: sess_old' }),
      batch('a', call('e', 'edit')),
      result('e'),
      end('a', 20)
    );
    assert.equal(r.rows[0].writesAwaitingAdvice, 0);
  }
});

test('closing a new tag in its own batch leaves the later replacement pending', () => {
  const replies = [
    result('p', { content: 'agent task: old\ntype: spawn\ntarget: plan' }),
    result('q', { content: 'agent task: new\ntype: spawn\ntarget: plan' }),
    result('c', { content: 'agent close: ok\ntag: plan\nsessionId: sess_old' }),
  ];
  for (const order of [
    [0, 1, 2],
    [1, 2, 0],
    [2, 0, 1],
  ]) {
    const r = measure(
      user('a'),
      run('a', 10),
      batch(
        'a',
        spawn('p', 'advisor', 'plan'),
        call('c', 'agent', { action: 'close', tag: 'plan' }),
        spawn('q', 'advisor', 'plan')
      ),
      ...order.map((i) => replies[i]),
      batch('a', call('e', 'edit')),
      result('e'),
      notify('a', 'agent', 'new', 'completed'),
      batch('a', call('w', 'write')),
      result('w'),
      end('a', 18)
    );
    assert.equal(r.rows[0].writesAwaitingAdvice, 1);
    assert.equal(r.rows[0].advice, 2);
  }
});

test('a deferred task card can repeat a tag ending in sess_ without identifying a session', () => {
  const tag = 'plan sess_example';
  for (const action of ['status', 'read']) {
    const replay = (selector) =>
      measure(
        user('a'),
        run('a', 10),
        batch('a', spawn('p', 'advisor', tag)),
        result('p', { content: `agent task: job\ntype: spawn\ntarget: ${tag}` }),
        batch('a', call('v', 'agent', { action, task_id: 'job' })),
        result('v', { content: `agent task: job\ntype: spawn\ntarget: ${tag}\nagent: advisor` }),
        batch('a', call('c', 'agent', { action: 'close', ...selector })),
        result('c', { content: `agent close: ok\ntag: ${tag}\nsessionId: ${selector.sessionId ?? 'sess_real'}` }),
        batch('a', call('e', 'edit')),
        result('e'),
        end('a', 18)
      ).rows[0].writesAwaitingAdvice;
    assert.equal(replay({ tag }), 0);
    assert.equal(replay({ sessionId: 'sess_example' }), 1);
  }
});

test('a task card supplies missing session roles for later sends without reviving completed work', () => {
  for (const action of ['status', 'read']) {
    for (const agent of ['advisor', 'reviewer']) {
      const replay = (session, detail, target) =>
        measure(
          user('a'),
          run('a', 1),
          batch('a', spawn('p', agent)),
          result('p', { content: 'agent task: origin\ntype: spawn' }),
          notify('a', 'agent', 'origin', 'completed'),
          batch('a', send('s', 'generated')),
          result('s', { content: 'agent task: job\ntype: send\ntarget: generated sess_real' }),
          batch('a', call('v', 'agent', { action, task_id: 'job' })),
          result('v', {
            content: `agent task: job\nstatus: running\ntype: send\ntarget: generated ${session}${detail}`,
          }),
          notify('a', 'agent', 'job', 'completed'),
          end('a', 5),
          user('b'),
          run('b', 10),
          batch('b', call('early', 'edit')),
          result('early'),
          batch('b', call('next', 'agent', { action: 'send', ...target })),
          result('next', { content: 'agent task: followup\ntype: send\ntarget: generated sess_real' }),
          batch('b', call('e', 'edit'), call('h', 'shell', { command: 'git apply patch' })),
          result('e'),
          result('h'),
          end('b', 20)
        ).rows[0];
      for (const target of [{ tag: 'generated' }, { sessionId: 'sess_real' }]) {
        const detail = `\nagent: ${agent}`;
        const r = replay('sess_real', detail, target);
        assert.equal(r.other, 0);
        assert.equal(r.reviews, Number(agent === 'reviewer'));
        assert.equal(r.reviewerFollowups, r.reviews);
        assert.equal(r.advice, Number(agent === 'advisor'));
        assert.equal(r.writesAwaitingAdvice, r.advice);
        assert.equal(r.shellHintsAwaitingAdvice, r.advice);
        assert.equal(replay('sess_real', '', target).other, 1);
        assert.equal(replay('sess_real', `\n${detail}`, target).other, 1);
        assert.equal(replay('sess_different', detail, target).other, 1);
      }
    }
  }
});

test('read and status can identify a deferred task without dispatching or rebinding its tag', () => {
  const replay = (action, card, replace = false) =>
    measure(
      user('a'),
      run('a', 1),
      batch('a', spawn('p', 'advisor', 'plan review')),
      result('p', { content: 'agent task: one\nstatus: running\ntype: spawn\ntarget: plan review' }),
      end('a', 4),
      user('b'),
      run('b', 10),
      batch('b', call('v', 'agent', { action, task_id: 'one' })),
      result('v', card),
      batch('b', call('c', 'agent', { action: 'close', sessionId: 'sess_plan' })),
      result('c', { content: 'agent close: ok\ntag: plan review\nsessionId: sess_plan' }),
      batch('b', call('e', 'edit'), call('h', 'shell', { command: 'git apply patch' })),
      result('e'),
      result('h'),
      ...(replace
        ? [
            batch('b', spawn('w', 'worker', 'plan review')),
            result('w', { content: 'agent task: two\ntype: spawn\ntarget: plan review' }),
            batch('b', call('again', 'agent', { action, task_id: 'one' })),
            result('again', { content: card.content.replace('running', 'cancelled') }),
            batch('b', send('s', 'plan review')),
            result('s', { content: 'agent task: next\ntype: send\ntarget: plan review sess_worker' }),
          ]
        : []),
      end('b', 18)
    );
  const content = 'agent task: one\nstatus: running\ntype: spawn\ntarget: plan review sess_plan\nagent: advisor';
  for (const action of ['status', 'read']) {
    const r = replay(action, { content });
    assert.equal(r.rows[0].writesAwaitingAdvice, 0);
    assert.equal(r.rows[0].shellHintsAwaitingAdvice, 0);
    assert.equal(r.roles.advisor, undefined);
    assert.equal(r.untrackedAdvice, 0);
    const replaced = replay(action, { content }, true);
    assert.equal(replaced.roles.worker.send, 1);
    assert.equal(replaced.roles.advisor, undefined);
    for (const card of [
      { content, toolKind: 'error' },
      { content: content.replace('one', 'different') },
      { content: 'agent task: one\nstatus: running\ntarget: plan review\n\ntarget: plan review sess_plan' },
    ]) {
      const row = replay(action, card).rows[0];
      assert.equal(row.writesAwaitingAdvice, 1);
      assert.equal(row.shellHintsAwaitingAdvice, 1);
    }
  }
});

test('a delayed tag close settles the original advice and preserves the replacement and unrelated advice', () => {
  const replay = (first, last, ...followup) =>
    measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('p', 'advisor', 'plan'), spawn('q', 'advisor', 'check')),
      result('p', { content: 'agent task: old\ntype: spawn\ntarget: plan' }),
      result('q', { content: 'agent task: other\ntype: spawn\ntarget: check' }),
      batch('a', call('s', 'agent', { action: 'send', sessionId: 'sess_old' })),
      result('s', { content: 'agent message queued\ntarget: plan sess_old\nagent: advisor\nqueueDepth: 1' }),
      ...followup,
      batch('a', call('c', 'agent', { action: 'cancel', tag: 'plan' }), spawn('n', 'advisor', 'plan')),
      result('n', { content: 'agent task: new\ntype: spawn\ntarget: plan' }),
      result('c', { content: 'agent close: ok\ntag: plan\nsessionId: sess_old' }),
      notify('a', 'agent', first, 'completed'),
      batch('a', call('e', 'edit')),
      result('e'),
      notify('a', 'agent', last, 'completed'),
      batch('a', call('w', 'write'), send('t', 'plan')),
      result('w'),
      result('t', { content: 'agent task: followup\ntype: send\ntarget: plan sess_new' }),
      end('a', 20)
    );
  const r = replay('other', 'new');
  assert.deepEqual(replay('new', 'other'), r);
  for (const [first, last] of [
    ['other', 'new'],
    ['new', 'other'],
  ]) {
    const linked = replay(
      first,
      last,
      batch('a', send('link', 'plan')),
      result('link', { content: 'agent message queued\ntarget: plan sess_old\nagent: advisor\nqueueDepth: 2' })
    );
    assert.equal(linked.rows[0].writesAwaitingAdvice, 1);
    assert.equal(linked.roles.advisor.send, 3);
  }
  assert.equal(r.rows[0].writesAwaitingAdvice, 1);
  assert.equal(r.roles.advisor.send, 2);
});

test('advice overlaps follow responses and notifications even when a batch returns out of order', () => {
  const r = measure(
    user('a'),
    run('a', 10),
    batch(
      'a',
      spawn('q', 'advisor', 'ask'),
      call('early', 'edit'),
      call('middle', 'write'),
      call('s', 'shell', { command: 'git apply patch' }),
      call('late', 'apply_patch')
    ),
    result('early'),
    result('q', { content: 'agent task: q1' }),
    result('middle'),
    notify('a', 'agent', 'q1', 'failed'),
    result('s'),
    result('late'),
    end('a', 20)
  );
  assert.equal(r.rows[0].edits, 3);
  assert.equal(r.rows[0].writesAwaitingAdvice, 1);
  assert.equal(r.rows[0].shellHintsAwaitingAdvice, 0);
});

test('batched completions settle the same advice and tests as individual notices', () => {
  const replay = (...notices) =>
    measure(
      user('a'),
      run('a', 10),
      batch('a', spawn('q', 'advisor', 'ask'), call('t', 'shell', { command: 'npm test' })),
      result('q', { content: 'agent task: advice' }),
      result('t', { toolMeta: { executionId: 'test' } }),
      end('a', 12),
      ...notices,
      run('b', 20),
      batch('b', call('e', 'edit'), call('s', 'shell', { command: 'npm test' })),
      result('e'),
      result('s'),
      end('b', 22)
    );
  const notices = [
    notify('b', 'shell', 'other', 'completed'),
    notify('b', 'agent', 'advice', 'completed'),
    notify('b', 'shell', 'test', 'cancelled'),
  ];
  const executions = notices.map((n) => n.body.inline.meta.execution);
  const completions = executions.map(({ id, surface, status }) => ({ executionId: id, surface, status }));
  const r = replay(
    item('b', 'user', {
      meta: {
        source: 'task-notification',
        execution: executions[0],
        transcript: { completions, consumedExecutionIds: executions.map((x) => x.id) },
      },
    })
  );
  assert.equal(r.rows[0].writesAwaitingAdvice, 0);
  assert.equal(r.roles.lead.cancelledTests, 1);
  assert.equal(r.roles.lead.laterTests, 1);
  assert.deepEqual(r, replay(...notices));
});

test('terminal task reads settle only their execution, once, in the receiving window', () => {
  const read = (id, executionId, status, code = 'task-completion') => [
    batch('b', call(id, 'task', { action: 'read', task_id: executionId })),
    result(id, { toolMeta: { code, executionId, status } }),
  ];
  for (const status of ['completed', 'failed', 'cancelled']) {
    const history = [
      header(),
      user('a'),
      run('a', 1),
      batch('a', spawn('q', 'advisor', 'ask'), call('t', 'shell', { command: 'npm test' })),
      result('q', { content: 'agent task: advice' }),
      result('t', { toolMeta: { executionId: 'test' } }),
      end('a', 5),
      user('b'),
      run('b', 10),
      ...read('other', 'advice-2', status),
      ...read('live', 'advice', 'running', 'task-view'),
      ...read('invalid', 'advice', 'running'),
      batch('b', call('before', 'edit')),
      result('before'),
      ...read('done', 'advice', status),
      ...read('stop', 'test', 'cancelled'),
      batch('b', call('after', 'edit'), call('retry', 'shell', { command: 'npm test' })),
      result('after'),
      result('retry'),
      ...(status === 'completed' ? [notify('b', 'shell', 'test', 'cancelled')] : []),
      batch('b', call('again', 'shell', { command: 'npm test' })),
      result('again'),
      end('b', 20),
    ];
    const report = sample();
    measureSession(report, history, 10, 40);
    assert.equal(report.requests[0].writesAwaitingAdvice, 1);
    assert.equal(report.roles.lead.cancelledTests, 1);
    assert.equal(report.roles.lead.laterTests, 1);
    const earlier = sample();
    measureSession(earlier, history, 0, 10);
    assert.equal(earlier.roles.lead.cancelledTests, 0);
  }
});

test('a cancellation preceding an automatic start belongs to the notifying run', () => {
  const history = [
    user('a'),
    run('a', 10),
    batch('a', call('s', 'shell', { command: 'npm test' })),
    result('s', { toolMeta: { executionId: 'bg' } }),
    end('a', 12),
    notify('b', 'shell', 'bg', 'cancelled'),
    run('b', 20),
    batch('b', call('t', 'shell', { command: 'npm test' })),
    result('t'),
    end('b', 25),
  ];
  for (const [since, before, expected] of [
    [10, 40, 1],
    [20, 40, 1],
    [10, 20, 0],
  ]) {
    const report = sample();
    measureSession(report, [header(), ...history], since, before);
    assert.equal(report.roles.lead.cancelledTests, expected);
    assert.equal(report.roles.lead.laterTests, expected);
  }
});

test('track only matched advisor notifications, not other tasks or the whole request', () => {
  const r = measure(
    user('a'),
    run('a', 10),
    batch('a', spawn('q', 'advisor', 'ask')),
    result('q', { content: 'agent task: q1\nstatus: running' }),
    notify('a', 'agent', 'q2', 'completed'),
    batch('a', call('s', 'shell', { command: 'Path(p).write_text(value)' }), call('p', 'apply_patch')),
    result('p'),
    result('s'),
    notify('a', 'agent', 'q1', 'completed'),
    batch('a', call('w', 'write'), spawn('r', 'reviewer', 'read')),
    result('w'),
    result('r'),
    end('a', 15)
  );
  const row = r.rows[0];
  assert.equal(r.withAdvisor, 1);
  assert.equal(r.reviewOnly, 0);
  assert.equal(row.edits, 2);
  assert.equal(row.writesAwaitingAdvice, 1);
  assert.equal(row.shellHintsAwaitingAdvice, 1);
  assert.equal(row.editsBeforeReview, 2);
});

test('failed and missing results do not create workers or count as successful edits', () => {
  const r = measure(
    user('a'),
    run('a', 10),
    batch('a', spawn('x', 'worker', 'w'), call('y', 'edit'), spawn('z', 'worker', 'w')),
    result('x', { toolKind: 'error' }),
    result('y', { toolKind: 'error' }),
    end('a', 20)
  );
  assert.equal(r.unmatchedCalls, 1);
  assert.equal(r.failedDelegations, 1);
  assert.equal(r.withWorker, 0);
  assert.equal(r.rows[0].edits, 0);
});

test('distinguish dispatches, automatic runs, test cancellation and later test calls', () => {
  const report = sample();
  measureSession(
    report,
    [
      header(),
      user('a'),
      run('a', 1),
      batch('a', call('e', 'edit'), spawn('x', 'senior-worker-2', 'w')),
      result('x'),
      result('e'),
      end('a', 4),
    ],
    0,
    10
  );
  measureSession(
    report,
    [
      header('senior-worker-2'),
      run('a', 2),
      batch('a', call('s', 'shell', { command: 'npx playwright test' })),
      result('s', { toolMeta: { executionId: 'bg' } }),
      notify('a', 'shell', 'bg', 'cancelled'),
      notify('a', 'shell', 'bg', 'cancelled'),
      end('a', 5),
      run('b', 6),
      batch('b', call('t', 'shell', { command: 'npm test' })),
      result('t'),
      end('b', 8),
    ],
    0,
    10
  );
  const r = summarize(report, true);
  assert.equal(r.withWorker, 1);
  assert.equal(r.implementationRuns, 2);
  assert.equal(r.rows[0].firstWorkerCall, 2);
  assert.equal(r.rows[0].editsBeforeWorker, 1);
  assert.equal(r.roles['senior-worker-2'].cancelledTests, 1);
  assert.equal(r.roles['senior-worker-2'].laterTests, 1);
  assert(!('rows' in summarize(report)));
});

function line(n, body) {
  const payload = typeof body === 'string' ? body : JSON.stringify(body);
  return (
    n.toString(16).padStart(16, '0') +
    ' ' +
    Buffer.byteLength(payload).toString(16).padStart(8, '0') +
    ' 00000000 00000000 ' +
    payload +
    '\n'
  );
}

function grouped(n, first, second, separate = false) {
  const members = line(n, first) + line(n + 1, second);
  const size = Buffer.byteLength(members).toString(16).padStart(16, '0');
  const marker = `00000002 ${size} ${'0'.repeat(64)}`;
  return (separate ? line(n - 1, `#gfile ${marker} {"k":"checkpoint"}`) : line(n, `#group ${marker}`)) + members;
}

function externalMeta(data, n, initial = false) {
  // mixdog-ai cache_tail Book v5 persists receipts by route and block:digest.
  const change = tokens(n).change.inline;
  change.unset = [];
  const route = {};
  for (let i = 0; i < 2100; i++) {
    const digest = createHash('sha256').update(String(i)).digest('hex');
    route[`${i}:${digest}`] = { ttlMs: 3600000, touchedAt: 1800000000000, extent: null };
  }
  change.set.cacheTailBook = {
    v: 5,
    generation: 0,
    rebuilt: false,
    sent: true,
    lastSendAt: 1800000000000,
    receipts: { route },
    disposition: null,
  };
  const value = initial ? { agent: 'lead', ...change.set } : change;
  const bytes = Buffer.from(JSON.stringify(value));
  assert(bytes.length > 256 * 1024);
  const hex = createHash('sha256').update(bytes).digest('hex');
  const dir = join(data, 'blobs', 'sha256', hex.slice(0, 2));
  mkdirSync(dir, { recursive: true });
  const path = join(dir, hex);
  writeFileSync(path, bytes);
  const blob = { digest: `sha256:${hex}`, bytes: bytes.length, mediaType: 'application/json' };
  const event = initial ? { k: 'session', header: { blob } } : { k: 'meta', change: { blob } };
  return { event, path, bytes };
}

test('an external initial header supplies the same fork identity and baseline as an inline header', async (t) => {
  const data = tempDirFor(t, 'fork-header');
  const root = join(data, 'sessions');
  mkdirSync(join(root, 'thread'), { recursive: true });
  const { event, path } = externalMeta(data, 100, true);
  const after = externalMeta(data, 105).event;
  const replay = async (initial, strict = true) => {
    const base = { session: 'parent', log_id: 'log', end_ordinal_exclusive: 42 };
    const events = [{ ...initial, base }, user('a'), run('a', 10), after, end('a', 14)];
    writeFileSync(join(root, 'thread', 'log.000000'), events.map((e, i) => line(42 + i, e)).join(''));
    return measureLogs(root, 10, 20, strict);
  };
  const expected = await replay({
    k: 'session',
    header: { inline: { agent: 'lead', ...tokens(100).change.inline.set } },
  });
  assert.equal(expected.roles.lead.uncachedInput, 5);
  assert.equal(expected.requests[0].output, 10);
  assert.deepEqual(await replay(event), expected);
  unlinkSync(path);
  await assert.rejects(replay(event), /unreadable/);
  assert.deepEqual(await replay(event, false), { ...sample(), unavailable: 1 });
});

test('external usage before and inside the window counts the same deltas as inline usage', async (t) => {
  const data = tempDirFor(t, 'usage');
  const root = join(data, 'sessions');
  mkdirSync(join(root, 'thread'), { recursive: true });
  const replay = async (previous, current) => {
    const events = [
      header(),
      user('a'),
      run('a', 1),
      previous,
      end('a', 4),
      user('b'),
      run('b', 10),
      current,
      end('b', 14),
    ];
    writeFileSync(join(root, 'thread', 'log.000000'), events.map((e, i) => line(i, e)).join(''));
    return measureLogs(root, 10, 20, true);
  };
  const expected = await replay(tokens(100), tokens(105));
  for (const stats of [expected.roles.lead, expected.requests[0]]) {
    assert.equal(stats.uncachedInput, 5);
    assert.equal(stats.output, 10);
  }
  const before = externalMeta(data, 100).event;
  const after = externalMeta(data, 105).event;
  assert.deepEqual(await replay(before, tokens(105)), expected);
  assert.deepEqual(await replay(tokens(100), after), expected);
  assert.deepEqual(await replay(before, after), expected);
});

test('unreadable metadata excludes the whole selected session or fails strict sampling', async (t) => {
  const data = tempDirFor(t, 'bad-meta');
  const root = join(data, 'sessions');
  mkdirSync(join(root, 'thread'), { recursive: true });
  const { event, path, bytes } = externalMeta(data, 100);
  const check = async (meta) => {
    const events = [header(), user('a'), run('a', 1), tokens(2), meta, end('a', 4)];
    writeFileSync(join(root, 'thread', 'log.000000'), events.map((e, i) => line(i, e)).join(''));
    assert.deepEqual(await measureLogs(root, 0, 10), { ...sample(), unavailable: 1 });
    await assert.rejects(measureLogs(root, 0, 10, true), /unreadable/);
    assert.deepEqual(await measureLogs(root, 10, 20, true), sample());
  };
  for (const invalid of [{ bytes: bytes.length - 1 }, { digest: 'sha256:invalid' }, { mediaType: 'text/plain' }]) {
    await check({ k: 'meta', change: { blob: { ...event.change.blob, ...invalid } } });
  }
  // Keep the JSON valid and the size unchanged to isolate digest verification.
  writeFileSync(path, bytes.toString().replace('"v":5', '"v":4'));
  await check(event);
  unlinkSync(path);
  await check(event);
});

test('queued send order does not affect released advice across windows and close selectors', async (t) => {
  const data = tempDirFor(t, 'advice');
  const root = join(data, 'sessions');
  mkdirSync(join(root, 'thread'), { recursive: true });
  const baseline = externalMeta(data, 100).event;
  // Match render_task, render_queued and render_closed, including the automatic notification text.
  const spawnAck = (task, tag, session) =>
    `agent task: ${task}\nstatus: running\ntype: spawn\ntarget: ${tag}${session}\nnotification: completion will be delivered automatically.`;
  const replay = async (order, initial, selector, status) => {
    const events = [
      header(),
      user('a'),
      run('a', 1),
      baseline,
      batch('a', spawn('p', 'advisor', 'plan review'), spawn('q', 'advisor', 'other')),
      result('p', { content: spawnAck('original', 'plan review', initial) }),
      result('q', { content: spawnAck('other', 'other', ' sess_other') }),
    ];
    for (const [i, target] of order.entries()) {
      const id = String(i + 1);
      events.push(
        batch('a', call(id, 'agent', { action: 'send', message: 'follow up', ...target })),
        result(id, {
          content: `agent message queued\ntarget: plan review sess_plan\nagent: advisor\nqueueDepth: ${id}\nnotification: completion of the turn that takes this message will be delivered automatically.`,
        })
      );
    }
    events.push(
      end('a', 4),
      user('b'),
      run('b', 10),
      tokens(105),
      batch('b', call('c', 'agent', { action: 'close', ...selector })),
      result('c', {
        content: `agent close: ${status}\ntag: plan review\nsessionId: sess_plan${selector.task_id ? '\ntask_id: original' : ''}`,
      }),
      batch('b', call('e', 'edit')),
      result('e'),
      notify('b', 'agent', 'other', 'completed'),
      batch('b', call('w', 'write'), call('s', 'shell', { command: 'git apply patch' })),
      result('w'),
      result('s'),
      notify('b', 'agent', 'original', 'cancelled'),
      notify('b', 'agent', 'original', 'cancelled'),
      batch('b', call('last', 'edit')),
      result('last'),
      end('b', 18)
    );
    writeFileSync(join(root, 'thread', 'log.000000'), events.map((e, i) => line(i, e)).join(''));
    return (await measureLogs(root, 10, 20, true)).requests[0];
  };
  const tag = { tag: 'plan review' };
  const direct = { sessionId: 'sess_plan' };
  const expected = await replay([tag], '', tag, 'ok');
  assert.equal(expected.edits, 3);
  assert.equal(expected.writesAwaitingAdvice, 1);
  assert.equal(expected.shellWriteHints, 1);
  assert.equal(expected.shellHintsAwaitingAdvice, 0);
  assert.equal(expected.uncachedInput, 5);
  assert.equal(expected.output, 10);
  for (const initial of ['', ' sess_plan']) {
    for (const order of [
      [direct, tag],
      [tag, direct],
      [direct, tag, tag, direct],
    ]) {
      for (const selector of [tag, direct, { task_id: 'original' }]) {
        assert.deepEqual(await replay(order, initial, selector, 'ok'), expected);
      }
    }
  }
  const failed = await replay([direct, tag], '', tag, 'not closed');
  assert.equal(failed.writesAwaitingAdvice, 2);
  assert.equal(failed.shellHintsAwaitingAdvice, 1);
});

test('a fork starts at its declared base ordinal and counts only its own runs', async (t) => {
  const dir = tempDirFor(t, 'fork');
  const path = join(dir, 'thread');
  mkdirSync(path);
  const fork = { ...header(), base: { session: 'parent', log_id: 'base', end_ordinal_exclusive: 8 } };
  writeFileSync(join(path, 'log.000000'), line(8, fork) + grouped(9, user('a'), run('a', 10)) + line(11, end('a', 20)));
  const r = await measureLogs(dir, 0, 40, true);
  assert.equal(r.requests.length, 1);
  assert.equal(r.roles.lead.elapsedMs, 10);
  writeFileSync(join(path, 'log.000000'), line(0, fork) + grouped(1, user('a'), run('a', 10)));
  await assert.rejects(measureLogs(dir, 0, 40, true), /unreadable/);
});

test('a separate group file consumes a checkpoint ordinal and rejects missing members', async (t) => {
  const dir = tempDirFor(t, 'group');
  const path = join(dir, 'thread');
  mkdirSync(path);
  writeFileSync(join(path, 'log.000000'), line(0, header()));
  const file = join(path, 'log.000002');
  const group = grouped(2, user('a'), run('a', 10), true);
  writeFileSync(file, group);
  writeFileSync(join(path, 'log.000003'), line(4, end('a', 20)));
  assert.equal((await measureLogs(dir, 0, 40, true)).roles.lead.elapsedMs, 10);
  writeFileSync(file, group.slice(0, -line(3, run('a', 10)).length));
  assert.equal((await measureLogs(dir, 0, 40)).unavailable, 1);
});

test('multibyte frames, group ordinals and torn logs are handled without returning partial sessions', async (t) => {
  const dir = tempDirFor(t, 'delegation');
  const path = join(dir, 'thread');
  mkdirSync(path);
  writeFileSync(join(path, 'log.000000'), line(0, header()) + grouped(1, user('첫 요청'), run('첫 요청', 10)));
  writeFileSync(join(path, 'log.000001'), line(3, end('첫 요청', 30)));
  const r = await measureLogs(dir, 0, 40, true);
  assert.equal(r.roles.lead.elapsedMs, 20);
  const complete = grouped(3, end('첫 요청', 30), tokens(1));
  writeFileSync(join(path, 'log.000001'), complete.slice(0, -line(4, tokens(1)).length));
  assert.equal((await measureLogs(dir, 0, 40)).unavailable, 1);
  await assert.rejects(measureLogs(dir, 0, 40, true), /unreadable/);
});
test('parallel fresh reviewers are separate from reuse and tags cannot leak between sessions', () => {
  const report = sample();
  measureSession(
    report,
    [
      header(),
      user('a'),
      run('a', 10),
      batch('a', spawn('r', 'reviewer', 't'), spawn('s', 'reviewer', 's')),
      result('r'),
      result('s'),
      end('a', 13),
    ],
    10,
    40
  );
  measureSession(
    report,
    [header(), user('b'), run('b', 15), batch('b', send('x', 't')), result('x'), end('b', 16)],
    10,
    40
  );
  const r = summarize(report);
  assert.equal(r.roles.other.send, 1);
  assert.equal(r.repeatedReview, 1);
  assert.equal(r.reviewerReuse, 0);
  assert.equal(r.reviewOnly, 1);
});

test('an automatic continuation of an earlier request cannot create a review-only request', () => {
  const r = measure(
    user('a'),
    run('a', 1),
    end('a', 5),
    run('b', 12),
    batch('b', spawn('x', 'reviewer', 't')),
    result('x'),
    end('b', 20)
  );
  assert.equal(r.outsideRequestRuns, 1);
  assert.equal(r.requests, 0);
  assert.equal(r.roles.lead.tools, 1);
  assert.equal(r.reviewOnly, 0);
  assert.equal(r.roles.reviewer?.spawn, 1);
});

test('an automatic run counts sends and diagnostics without requiring a request row', () => {
  const r = measure(
    user('a'),
    run('a', 1),
    batch('a', spawn('r', 'reviewer', 'read')),
    result('r'),
    end('a', 5),
    run('b', 10),
    batch('b', send('s', 'read'), spawn('err', 'worker', 'w'), spawn('q', 'advisor', 'ask')),
    end('b', 15),
    run('c', 40),
    result('s'),
    result('err', { toolKind: 'error' }),
    result('q', { content: 'agent message queued\ntarget: ask sess_advice\nagent: advisor' }),
    batch('c', send('later', 'read')),
    result('later'),
    end('c', 45)
  );
  assert.equal(r.failedDelegations, 1);
  assert.equal(r.untrackedAdvice, 1);
  assert.equal(r.roles.reviewer.spawn, 0);
  assert.equal(r.roles.reviewer.send, 1);
  assert.equal(r.roles.advisor.spawn, 1);
  assert.equal(r.reviewerReuse, 0);
  assert.deepEqual(r.rows, []);
});

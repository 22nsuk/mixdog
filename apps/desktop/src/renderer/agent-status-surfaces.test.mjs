import assert from 'node:assert/strict';
import test, { after } from 'node:test';
import React, { act } from 'react';
import { installTestDom } from './test-support/test-dom.mjs';
import { getTimeFormat, setTimeFormat } from './time-format-preference.ts';

// react-dom's one-time event-support detection needs a DOM at import time.
const { restore: restoreBootstrapDom } = installTestDom(null);
after(restoreBootstrapDom);
const [
  { desktopAgentActivityState, desktopAgentFailureReason },
  { agentElapsedText },
  { ComposerDock },
  { defaultSessionLaneStore },
  { clearBranchSegmentCache },
  { resetDismissedShellJobsCache },
  { LiveActivity },
  { resetBotOrder, setGroupHidden },
] = await Promise.all([
  import('../shared/agent-activity.ts'),
  import('./agent-row-meta.ts'),
  import('./ComposerDock.tsx'),
  import('./session-lane-store.ts'),
  import('./WorktreeIslandSegment.tsx'),
  import('./background-jobs-dismissed-store.ts'),
  import('./transcript-status.tsx'),
  import('./bot-order-store.ts'),
]);

const NOW = Date.now();
const iso = (ms) => new Date(ms).toISOString();
function mount(t, host) {
  // The Agents section is hidden by default; these tests opt in like a user.
  resetBotOrder();
  setGroupHidden('agents', false);
  const { dom, root } = installTestDom(t, {
    jsdom: { url: 'http://localhost/' },
    expose: [
      'HTMLElement',
      'Element',
      'Node',
      'KeyboardEvent',
      'MouseEvent',
      'MutationObserver',
      'navigator',
      'getComputedStyle',
    ],
    rootId: 'root',
  });
  t.after(() => act(async () => resetBotOrder()));
  dom.window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} });
  dom.window.requestAnimationFrame = (callback) => dom.window.setTimeout(() => callback(Date.now()), 16);
  dom.window.cancelAnimationFrame = (id) => dom.window.clearTimeout(id);
  // Every subscriber of the window's sections hears the pool, as the core's pushes reach each one.
  const poolListeners = new Set();
  let poolRows = [];
  dom.window.mixdogDesktop = {
    listAgentPool: async () => poolRows,
    subscribeAgentPool: (listener) => {
      poolListeners.add(listener);
      return () => poolListeners.delete(listener);
    },
    ...host,
  };
  clearBranchSegmentCache();
  resetDismissedShellJobsCache();
  t.after(() => defaultSessionLaneStore.clear());
  const publishPool = (rows) =>
    act(async () => {
      poolRows = rows;
      for (const listener of [...poolListeners]) listener(rows);
    });
  return { root, document: dom.window.document, window: dom.window, publishPool };
}

const lead = {
  tag: 'lead:lead-a',
  agent: 'lead',
  sessionId: 'lead-a',
  ownerSessionId: 'lead-a',
  status: 'running',
  stage: 'running',
  startedAt: NOW - 60_000,
};
const worker = (tag, overrides = {}) => ({
  tag,
  agent: 'worker',
  sessionId: `s-${tag}`,
  ownerSessionId: 'lead-a',
  parentSessionId: 'lead-a',
  status: 'idle',
  stage: 'idle',
  startedAt: NOW - 50_000,
  idleSince: iso(NOW - 10_000),
  settledAt: iso(NOW - 10_000),
  ...overrides,
});

test('a failed or watchdog-stopped agent is failed with its reason, never a completion or a rest', () => {
  for (const status of ['failed', 'error', 'timeout', 'fail']) {
    assert.equal(desktopAgentActivityState({ status, stage: status }, { unread: true }), 'failed', status);
  }
  // Failure is classified before the generic finished bucket; a cancel still outranks it.
  assert.equal(desktopAgentActivityState({ status: 'cancelled', stage: 'error' }), 'cancelled');
  // The copied runtime phase never fails a worker whose lifecycle still runs.
  assert.equal(desktopAgentActivityState({ status: 'running', stage: 'error' }), 'running');
  assert.equal(desktopAgentFailureReason({ status: 'failed', failureReason: 'process-restart' }), 'process-restart');
  assert.equal(desktopAgentFailureReason({ status: 'failed', failureReason: 'stalled' }), 'stalled');
  assert.equal(desktopAgentFailureReason({ status: 'error' }), 'error');
  assert.equal(desktopAgentFailureReason({ status: 'idle', failureReason: 'stalled' }), '');
  const restarted = { status: 'failed', stage: 'failed', failureReason: 'process-restart' };
  assert.equal(agentElapsedText('failed', restarted, NOW), 'Failed');
  assert.equal(agentElapsedText('failed', { status: 'failed', failureReason: 'stalled' }, NOW), 'Failed');
});

test("the composer island's head reads as its segment, a failure is its row's state, and its foot has no Clean up", async (t) => {
  const { root, document, publishPool } = mount(t);
  const previousFormat = getTimeFormat();
  t.after(() => setTimeFormat(previousFormat));
  setTimeFormat('12h');
  const settledAt = new Date(2026, 9, 19, 14, 30).toISOString();
  await act(async () =>
    root.render(
      React.createElement(
        ComposerDock,
        {
          sessionId: 'lead-a',
          goalSubmissionId: '',
          showProjectSelector: false,
          reviewItems: [],
          reviewActive: true,
          reviewBusy: false,
          reviewSessionId: '',
          reviewCwd: '',
        },
        React.createElement('form', { className: 'composer' })
      )
    )
  );
  await publishPool([
    lead,
    worker('stalled', {
      status: 'failed',
      stage: 'failed',
      failureReason: 'stalled',
      provider: 'openai',
      model: 'gpt-6.3-astra',
      settledAt,
    }),
    worker('stopped', { status: 'cancelled', stage: 'cancelled', settledAt: null }),
    worker('rested'),
    worker('busy', { status: 'running', stage: 'running', idleSince: null }),
  ]);
  const segment = () => document.querySelector('.composer-island-seg-agents');
  assert.doesNotMatch(segment().title, /failed/);
  await act(async () => segment().click());
  const row = (tag) => document.querySelector(`.agent-pool-row[data-agent-tag="${tag}"] .agent-activity-elapsed`);
  assert.equal(row('stalled').textContent, 'Failed');
  const glyph = (tag) =>
    row(tag).closest('.agent-pool-row').querySelector('.agent-row-ring [data-glyph]').dataset.glyph;
  assert.equal(glyph('stalled'), 'failed');
  assert.equal(glyph('stopped'), 'dropped');
  assert.equal(glyph('rested'), 'complete');
  assert.equal(glyph('busy'), 'active');
  const meta = (tag) => row(tag).closest('.agent-pool-row').querySelector('.agent-settled-meta');
  assert.match(meta('stalled').querySelector('span').textContent, /astra/i);
  const end = meta('stalled').querySelector('time');
  assert.equal(end.dateTime, settledAt);
  assert.match(end.textContent, /^0?2:30\sPM$/u);
  assert.equal(meta('stopped'), null, 'idleSince alone does not prove the finish time');
  assert.equal(meta('busy'), null, 'a running worker must not show an old settle time');
  // "Agents 1 ●": the name, how many are in progress (the failed and the rested one are not), the mark; no state
  // counts beside it.
  assert.equal(document.querySelector('.composer-island-phead').textContent, 'Agents1');
  assert.ok(document.querySelector('.composer-island-phead .composer-island-head-count + .composer-island-mark-slot'));
  // The header keeps only the close button; the foot, with finished rows listed, holds no button at all.
  assert.equal(document.querySelectorAll('.composer-island-phead button').length, 1);
  assert.ok(document.querySelector('.composer-island-panel-foot'));
  assert.equal(document.querySelector('.composer-island-panel-foot button'), null);
});

test('the live status line shows the published quiet state and escalates with Stop', async (t) => {
  const aborted = [];
  const { root, document } = mount(t, {
    abortSession: async (sessionId) => {
      aborted.push(sessionId);
    },
  });
  const snapshot = (quiet) => ({
    sessionId: 'lead-a',
    busy: true,
    spinner: { active: true, mode: 'requesting', startedAt: Date.now() - 700_000, outputTokens: 12_400, quiet },
  });
  await act(async () => root.render(React.createElement(LiveActivity, { snapshot: snapshot(null) })));
  assert.equal(document.querySelector('.live-activity-quiet'), null);
  assert.ok(document.querySelector('.live-activity-tokens'), 'tokens show while progress counts');
  const since = Date.now() - 150_000;
  await act(async () =>
    root.render(React.createElement(LiveActivity, { snapshot: snapshot({ since, wait: 'provider', warnMs: 600_000 }) }))
  );
  const quiet = document.querySelector('.live-activity-quiet');
  assert.match(quiet.textContent, /waiting on provider/);
  assert.equal(quiet.querySelector('.quiet-cue-stop'), null);
  assert.ok(document.querySelector('.live-activity-tokens'), 'the token count stays beside the cue');
  await act(async () =>
    root.render(
      React.createElement(LiveActivity, {
        snapshot: snapshot({ since: Date.now() - 650_000, wait: 'provider', warnMs: 600_000 }),
      })
    )
  );
  assert.equal(document.querySelector('.live-activity-quiet').dataset.escalated, 'true');
  await act(async () => document.querySelector('.live-activity-quiet .quiet-cue-stop').click());
  assert.deepEqual(aborted, ['lead-a']);
});

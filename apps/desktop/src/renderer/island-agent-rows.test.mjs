import assert from 'node:assert/strict';
import test from 'node:test';
import { agentActivityGroups, islandAgentRows } from './agent-activity-model.ts';

const LEAD = 'lead-island';
const lead = {
  tag: `lead:${LEAD}`,
  sessionId: LEAD,
  ownerSessionId: LEAD,
  agent: 'lead',
  status: 'idle',
  stage: 'idle',
};
const child = (id, extra = {}) => ({
  tag: id,
  sessionId: id,
  ownerSessionId: LEAD,
  parentSessionId: LEAD,
  agent: 'worker',
  status: 'completed',
  stage: 'completed',
  ...extra,
});
const ids = (pool) => islandAgentRows(pool, LEAD).map((row) => row.node.sessionId);

test('agents the Lead closed drop out of the island rows and its count', () => {
  const pool = [lead, child('a'), child('b', { released: true }), child('c')];
  assert.deepEqual(ids(pool), ['a', 'c']);
  assert.deepEqual(ids([lead, child('a', { released: true })]), []);
});

test('a closed agent keeps its completed status and stays in the Agents window group', () => {
  const pool = [lead, child('a', { released: true })];
  const window = agentActivityGroups(pool, (id) => id === LEAD)[0];
  assert.deepEqual(
    window.nodes[0].children.map((node) => [node.sessionId, node.agent.status]),
    [['a', 'completed']]
  );
});

test('a reused agent (no released mark) and a reused descendant of a closed agent reappear', () => {
  const closedParent = child('p', { released: true });
  const reusedChild = child('q', { parentSessionId: 'p', status: 'running', stage: 'streaming' });
  assert.deepEqual(ids([lead, closedParent, reusedChild]), ['q']);
  assert.deepEqual(ids([lead, { ...closedParent, released: undefined }]), ['p']);
  const { released: _released, ...reused } = closedParent;
  assert.deepEqual(ids([lead, reused]), ['p']);
});

test('personal workers share display names with tool cards but have distinct island folds', async (t) => {
  const { installTestDom } = await import('./test-support/test-dom.mjs');
  const { root, document } = installTestDom(t, { rootId: 'root' });
  const React = (await import('react')).default;
  const { AgentGroupList } = await import('./island-agent-list.tsx');
  const agents = [
    ['advanced-worker-2', 'Advanced Worker'],
    ['advanced-worker', 'Advanced Worker'],
    ['senior-worker-2', 'Senior Worker'],
    ['custom-worker-2', 'Custom Worker 2'],
  ];
  const rows = islandAgentRows([lead, ...agents.map(([agent], i) => child(`fold-${i}`, { agent }))], LEAD);
  await React.act(async () => {
    root.render(
      React.createElement(AgentGroupList, {
        sessionId: LEAD,
        agents: rows,
        kindsOpen: false,
        usage: { agentRowTokens: new Map(), agentRowFloors: new Set() },
        clock: 0,
      })
    );
  });
  const folds = [...document.querySelectorAll('.composer-island-agent-fold')];
  assert.deepEqual(
    folds.map((fold) => fold.querySelector('.composer-island-agent-fold-name').textContent),
    agents.map(([, label]) => label)
  );
  assert.equal(new Set(folds.map((fold) => fold.dataset.fold)).size, agents.length);
});

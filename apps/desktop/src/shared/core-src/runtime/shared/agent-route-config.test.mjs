import assert from 'node:assert/strict';
import test from 'node:test';

import {
  isAgentDisabled,
  withAgentDisabled,
  withEffectiveDisabledAgents,
  withStoredDisabledAgents,
} from './agent-route-config.mjs';

test("the fork's former workers are off unless the user turned them on", () => {
  const states = (config) => ['advanced-worker-2', 'senior-worker-2'].map((id) => isAgentDisabled(config, id));
  const off = withEffectiveDisabledAgents({});
  assert.deepEqual(states(off), [true, true]);
  assert.deepEqual(withStoredDisabledAgents(off), {});
  const on = withAgentDisabled(
    withEffectiveDisabledAgents({ enabledAgents: ['advanced-worker-2'] }),
    'reviewer',
    false
  );
  assert.deepEqual(states(on), [false, true]);
  assert.deepEqual(withStoredDisabledAgents(on), { enabledAgents: ['advanced-worker-2', 'reviewer'] });
});

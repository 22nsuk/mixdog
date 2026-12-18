// Run with node --import tsx. Only a loopback provider sees these fresh, isolated threads.
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { stageExecutable, startCore, within } from '../../scripts/rust-core/lib/core-session.mjs';
import { startScriptedProvider } from '../../scripts/rust-core/lib/scripted-provider.mjs';

const [binary, root = '.'] = process.argv.slice(2);
if (!binary) throw Error('Pass a mixdogd executable and optional Mixdog package root');
const provider = 'custom-11111111-1111-4111-8111-111111111111';

async function measure(staged, model, orchestrationMode) {
  const endpoint = await startScriptedProvider({ tool: 'list', args: '{"path":"."}' });
  try {
    const config = { agent: { providers: {
      [provider]: { type: 'custom', name: 'fixture', protocol: 'openai-chat', baseURL: endpoint.baseURL, auth: 'none', models: [{ id: model }] },
    } } };
    const core = await startCore({
      root: mkdtempSync(join(scratch, 'profile-')), staged, config, readyTimeoutMs: 180000,
      extraEnv: { MIXDOG_BOOT_CORE_MEMORY: '0', MIXDOG_DISABLE_MCP: '1', MIXDOG_DISABLE_CHANNEL_START: '1' },
    });
    try {
      const projectPath = core.paths.workspace;
      const { thread } = await core.call('thread/start', {
        kind: 'task', projectPath, draft: { projectPath, route: { provider, model }, workflowId: 'default', orchestrationMode },
        session: { toolMode: 'full', approvalMode: 'implicit', autoWakeCompletions: false, webSearch: false, memory: false },
      });
      const threadId = thread.id;
      await core.call('turn/start', { threadId, input: { prompt: 'List this directory.', options: {} } });
      await within(endpoint.toolResult, 90000, 'local fixture');
      const request = JSON.parse(endpoint.requests[0].body);
      const status = await core.call('thread/contextStatus', { threadId, options: { inspect: true } });
      const { categories, entries } = status.inspection;
      const system = categories.find(c => c.key === 'system')?.estimatedTokens;
      const schema = entries.filter(x => x.kind === 'tool').reduce((sum, x) => sum + x.estimatedTokens, 0);
      if (!system || !schema || request.model !== model) throw Error('Missing prompt or tool estimate, or incorrect route');
      console.log(JSON.stringify({ model, orchestrationMode, system, schema, tools: request.tools.length }));
    } finally {
      if ((await core.stop()).code !== 0) throw Error('Core failed to shut down');
    }
  } finally {
    await endpoint.close();
  }
}

const scratch = mkdtempSync(join(tmpdir(), 'mixdog-prompt-'));
try {
  const staged = stageExecutable(join(scratch, 'bin'), resolve(binary), resolve(root));
  for (const model of ['claude-opus-5-5', 'gpt-6.3-astra']) {
    for (const mode of ['none', 'balanced']) await measure(staged, model, mode);
  }
} finally {
  rmSync(scratch, { recursive: true, force: true });
}

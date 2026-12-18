// Run with node --import tsx. Only a loopback provider sees these fresh, isolated threads.
import { cpSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { stageExecutable, startCore, within } from '../../scripts/rust-core/lib/core-session.mjs';
import { startScriptedProvider } from '../../scripts/rust-core/lib/scripted-provider.mjs';

const [binary, root = '.', experiment] = process.argv.slice(2);
if (experiment && experiment !== '--experiment') throw Error('Expected --experiment');
if (!binary) throw Error('Pass a mixdogd executable and optional Mixdog package root');
const provider = 'custom-11111111-1111-4111-8111-111111111111';

async function measure(staged, model, orchestrationMode, browser) {
  const endpoint = await startScriptedProvider({ tool: 'list', args: '{"path":"."}' });
  try {
    const config = { agent: { providers: {
      [provider]: { type: 'custom', name: 'fixture', protocol: 'openai-chat', baseURL: endpoint.baseURL, auth: 'none', models: [{ id: model }] },
    } } };
    const core = await startCore({
      root: mkdtempSync(join(scratch, 'profile-')), staged, config, readyTimeoutMs: 180000,
      extraEnv: { ...(browser === undefined ? {} : { MIXDOG_FEATURE_BROWSER: browser ? '1' : '0' }), MIXDOG_BOOT_CORE_MEMORY: '0', MIXDOG_DISABLE_MCP: '1', MIXDOG_DISABLE_CHANNEL_START: '1' },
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
      const summary = { model, orchestrationMode, system, schema, tools: request.tools.length };
      const prompt = request.messages.filter(m => m.role === 'system').map(m => m.content).join('\n');
      return { summary, prompt, definitions: request.tools };
    } finally {
      if ((await core.stop()).code !== 0) throw Error('Core failed to shut down');
    }
  } finally {
    await endpoint.close();
  }
}

// Compare the exact system messages delivered to an isolated loopback provider.
// Keep the control and treatment on the same binary and source tree.
async function compareRoutes() {
  const source = join(scratch, 'package');
  const routes = resolve(root, 'src/rules/routes');
  const files = ['astra.md', 'git.md'];
  const excluded = new Set(files.map(file => join(routes, file)));
  cpSync(resolve(root, 'src'), join(source, 'src'), {
    recursive: true,
    filter: path => !excluded.has(path),
  });
  const staged = stageExecutable(join(scratch, 'bin'), resolve(binary), source);
  const cases = [['gpt-6.3-astra', true], ['gpt-6.3-astra', false], ['gpt-6.2-sol', true], ['claude-opus-5-5', true], ['claude-mythos-5-2', true]];
  const control = [];
  for (const [model, browser] of cases) control.push(await measure(staged, model, 'balanced', browser));
  for (const file of files) cpSync(join(routes, file), join(source, 'src/rules/routes', file));
  const line = file => readFileSync(join(routes, file), 'utf8').trim().split('\n').at(-1);
  for (const [index, [model, browser]] of cases.entries()) {
    const before = control[index];
    const after = await measure(staged, model, 'balanced', browser);
    const expected = [['astra.md', model === 'gpt-6.3-astra' && browser], ['git.md', model.startsWith('gpt-')]];
    for (const [file, active] of expected) {
      const hint = line(file);
      if (before.prompt.includes(hint) || after.prompt.split(hint).length !== (active ? 2 : 1)) {
        throw Error(`Unexpected ${file} coverage on ${model}, browser=${browser}`);
      }
    }
    if (JSON.stringify(before.definitions) !== JSON.stringify(after.definitions)) throw Error('Tool schemas changed');
    console.log(JSON.stringify({ model, browser, control: before.summary.system, candidate: after.summary.system,
      delta: after.summary.system - before.summary.system, schema: after.summary.schema }));
  }
}

const scratch = mkdtempSync(join(tmpdir(), 'mixdog-prompt-'));
try {
  if (experiment) await compareRoutes();
  else {
    const staged = stageExecutable(join(scratch, 'bin'), resolve(binary), resolve(root));
    for (const model of ['claude-opus-5-5', 'gpt-6.3-astra']) {
      for (const mode of ['none', 'balanced']) console.log(JSON.stringify((await measure(staged, model, mode)).summary));
    }
  }
} finally {
  rmSync(scratch, { recursive: true, force: true });
}

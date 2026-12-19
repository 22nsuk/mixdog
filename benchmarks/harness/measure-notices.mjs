import { createServer } from 'node:http';
import { mkdtempSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { setTimeout as delay } from 'node:timers/promises';
import assert from 'node:assert/strict';
import { startCore } from '../../scripts/rust-core/lib/core-session.mjs';

// Only this loopback fixture reports large prompts. No model is contacted.
const binary = process.argv[2];
if (!binary) throw Error('Pass a mixdogd executable');
const model = 'fixture';
const provider = 'custom-11111111-1111-4111-8111-111111111111';
let used;
const requests = [];
const server = createServer(async (req, res) => {
  if (req.method !== 'POST' || !req.url.endsWith('/chat/completions')) return res.writeHead(204).end();
  let body = '';
  for await (const chunk of req) body += chunk;
  const { messages } = JSON.parse(body);
  requests.push(
    JSON.stringify(messages).match(/\[mixdog-runtime\] Context last measured:[^.]+\. Automatic compaction:[^.]+\./g) ??
      []
  );
  const tool = requests.length % 2 === 1;
  const delta = tool
    ? {
        tool_calls: [
          {
            index: 0,
            id: 'c' + requests.length,
            type: 'function',
            function: { name: 'list', arguments: '{"path":"."}' },
          },
        ],
      }
    : { content: 'done' };
  const chunk = (choices, usage) =>
    'data: ' +
    JSON.stringify({ id: 'fixture', model, object: 'chat.completion.chunk', created: 0, choices, usage }) +
    '\n\n';
  res.writeHead(200, { 'content-type': 'text/event-stream' });
  res.write(chunk([{ index: 0, delta: { role: 'assistant', ...delta }, finish_reason: null }]));
  res.write(chunk([{ index: 0, delta: {}, finish_reason: tool ? 'tool_calls' : 'stop' }]));
  res.end(chunk([], { prompt_tokens: used, completion_tokens: 1, total_tokens: used + 1 }) + 'data: [DONE]\n\n');
});
await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
const root = mkdtempSync(join(tmpdir(), 'mixdog-notice-'));
try {
  const config = {
    agent: {
      providers: {
        [provider]: {
          type: 'custom',
          name: 'local',
          protocol: 'openai-chat',
          baseURL: 'http://127.0.0.1:' + server.address().port + '/v1',
          auth: 'none',
          models: [{ id: model, contextWindow: 200000 }],
        },
      },
    },
  };
  const core = await startCore({
    root,
    bin: resolve(binary),
    config,
    extraEnv: { MIXDOG_BOOT_CORE_MEMORY: '0', MIXDOG_DISABLE_MCP: '1', MIXDOG_DISABLE_CHANNEL_START: '1' },
  });
  try {
    const projectPath = core.paths.workspace;
    for (used of [138000, 144000, 172000]) {
      requests.length = 0;
      const { thread } = await core.call('thread/start', {
        kind: 'task',
        projectPath,
        draft: { projectPath, route: { provider, model }, workflowId: 'default', orchestrationMode: 'none' },
        session: {
          toolMode: 'full',
          approvalMode: 'implicit',
          autoWakeCompletions: false,
          webSearch: false,
          memory: false,
        },
      });
      const threadId = thread.id;
      for (let turn = 1; turn <= 3; turn++) {
        await core.call('turn/start', { threadId, input: { prompt: 'List this directory.', options: {} } });
        const deadline = Date.now() + 30000;
        while (true) {
          if (Date.now() > deadline) throw Error('Timed out at request ' + requests.length);
          await delay(100);
          if (requests.length < turn * 2) continue;
          const { data } = await core.call('thread/list', { limit: 10 });
          const item = data.find((t) => t.id === threadId);
          if (item && !item.working && !item.leadWorking && item.status?.type !== 'active') break;
        }
      }
      const { messages } = await core.call('thread/modelMessages/list', { threadId, start: 0, limit: 100 });
      const saved = messages.filter((m) => m.turnReminder?.includes('[mixdog-runtime] Context last measured')).length;
      const counts = requests.map((a) => a.length);
      const notice = requests.flat()[0] ?? '';
      console.log(
        JSON.stringify({
          used,
          counts,
          saved,
          notice,
          bytes: Buffer.byteLength(notice),
          estimatedTextTokens: Math.ceil(notice.length / 4),
        })
      );
      // turnReminder is stored for inspection. Only fresh tail reminders should reach the wire.
      assert.equal(saved, requests.flat().length);
      if (notice) assert.ok(requests.flat().every((text) => text === notice && text.includes(used + '/200000')));
      assert.deepEqual(counts, used < 140000 ? [0, 0, 0, 0, 0, 0] : [0, 1, 1, 0, 1, 0]);
    }
  } finally {
    await core.stop();
  }
} finally {
  server.closeAllConnections();
  server.close();
  rmSync(root, { recursive: true, force: true });
}

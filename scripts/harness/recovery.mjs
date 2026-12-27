import { effectiveCall, modelBucket, routeKey } from './usage-quality.ts';

// Observations within one page. Do not retain model text, action targets, IDs or arguments.
export function recoverySample() {
  return {
    context: { measured: 0, afterCompaction: 0, identicalAcrossTurns: 0, estimatedTextTokens: 0 },
    astraBrowser: {
      calls: 0,
      errors: 0,
      staleSignals: 0,
      isolatedSignals: 0,
      freshSnapshots: 0,
      retriesAfterSnapshot: 0,
      normalAfterSnapshot: 0,
      directRetries: 0,
      directNormal: 0,
    },
  };
}

const notice =
  /^\[mixdog-runtime\] Context (last measured|after compaction \(estimated\)): \d+\/\d+ tokens \(\d+%\)\. Automatic compaction: (?:trigger \d+ tokens|off)\.$/;
const stale = /\bstale\b|\bdetached\b|ref not found|fresh snapshot/i;

export function measureRecovery({ context, astraBrowser: browser }, messages) {
  let previous;
  let turn = 0;
  let signal;
  let route;
  const pending = new Map();
  for (const message of messages) {
    if (message.role === 'user') {
      turn++;
      signal = undefined;
      pending.clear();
    }
    if (message.role === 'assistant') {
      for (const line of (message.turnReminder ?? '').split('\n')) {
        const match = notice.exec(line);
        if (!match) continue;
        context.estimatedTextTokens += Math.ceil(line.length / 4);
        if (match[1] === 'last measured') {
          context.measured++;
          if (previous?.text === line && previous.turn !== turn) context.identicalAcrossTurns++;
          previous = { text: line, turn };
        } else {
          context.afterCompaction++;
          previous = undefined;
        }
      }
      if (pending.size) signal = undefined;
      pending.clear();
      const next = routeKey(message.meta?.transcript);
      if (!next || route !== next) signal = undefined;
      route = next;
      if (modelBucket(message.meta?.transcript?.modelId) !== 'gpt-6.3-astra') {
        signal = undefined;
        continue;
      }
      const calls = (message.toolCalls ?? [])
        .map(effectiveCall)
        .filter((c) => ['browser', 'browser_devtools'].includes(c.name));
      browser.calls += calls.length;
      if (calls.length > 1) signal = undefined;
      for (const call of calls) pending.set(call.id, { call, single: calls.length === 1 });
    }
    if (message.role !== 'tool') continue;
    const item = pending.get(message.toolCallId);
    if (!item) continue;
    pending.delete(message.toolCallId);
    const { call, single } = item;
    const action = call.arguments?.action;
    const ok = message.toolKind === 'normal';
    const failed = message.toolKind === 'error';
    if (failed) browser.errors++;
    // Follow only the next browser action, optionally preceded by a successful snapshot.
    // Matching an action cannot prove that it affected the intended target.
    if (signal && single && ok && action === 'snapshot' && !signal.refreshed && signal.action !== 'snapshot') {
      browser.freshSnapshots++;
      signal.refreshed = true;
    } else {
      if (signal && single && (failed || ok) && call.name === signal.tool && action === signal.action) {
        browser[signal.refreshed ? 'retriesAfterSnapshot' : 'directRetries']++;
        if (ok) browser[signal.refreshed ? 'normalAfterSnapshot' : 'directNormal']++;
      }
      signal = undefined;
    }
    if (failed && stale.test(JSON.stringify(message.content ?? ''))) {
      browser.staleSignals++;
      if (single && typeof action === 'string' && action) {
        browser.isolatedSignals++;
        if (route) signal = { tool: call.name, action, refreshed: false };
      }
    }
  }
}

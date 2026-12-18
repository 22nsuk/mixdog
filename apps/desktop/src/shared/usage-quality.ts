// A bounded model-message sample. Only known identifiers and counts survive a page.
const tools = new Set(
  'read grep find glob code_graph list shell apply_patch edit agent explore todo task Skill load_tool web_search web_fetch git browser browser_devtools github visualize tidy computer worktree'.split(
    ' '
  )
);
const searches = new Set(['grep', 'glob', 'find', 'code_graph']);
const models = new Set(['claude-mythos-5-2', 'claude-opus-5-5', 'claude-haiku-5-5', 'gpt-6.2-sol', 'gpt-6.3-astra']);

export const toolBucket = (name: string) => (tools.has(name) ? name : 'other');
type Counts = Record<string, number>;
export function qualitySample() {
  return {
    sessions: 0,
    unavailable: 0,
    counts: { immediateRereads: 0, unchangedAfterError: 0 } as Counts,
    byModel: {} as Record<string, Counts>,
  };
}
export type QualitySample = ReturnType<typeof qualitySample>;

type Call = { id: string; name: string; arguments?: Record<string, unknown> };
type Message = {
  role: string;
  toolCalls?: Call[];
  toolCallId?: string;
  toolKind?: string;
  meta?: { transcript?: { modelId?: string } };
};
type Page = { messages: Message[]; messageCount: number };
type Thread = {
  id: string;
  createdAt: string | number;
  compactCount?: number;
  working?: boolean;
  agentWorking?: boolean;
  leadWorking?: boolean;
  status?: { type?: string };
};
type Reader = (method: string, params: object) => Promise<unknown>;

function createdAt(value: string | number) {
  const ms = Number(value);
  return Number.isFinite(ms) ? ms : Date.parse(String(value));
}

export function idleThreads(list: unknown, limit: number, since = 0) {
  return (list as { data: Thread[] }).data
    .filter(
      (t) =>
        !t.working &&
        !t.agentWorking &&
        !t.leadWorking &&
        t.status?.type !== 'active' &&
        (!since || createdAt(t.createdAt) >= since)
    )
    .slice(0, limit);
}

function add(counts: Counts, key: string, n = 1) {
  counts[key] = (counts[key] ?? 0) + n;
}

// JSON object order does not change the arguments. Array order matters.
function signature(call: Call) {
  return JSON.stringify([call.name, call.arguments], (_, value) =>
    value && typeof value === 'object' && !Array.isArray(value)
      ? Object.fromEntries(
          Object.keys(value)
            .sort()
            .map((key) => [key, value[key]])
        )
      : value
  );
}

export function measurePage(sample: QualitySample, page: Page, compactions = 0) {
  const { counts, byModel } = sample;
  const pending = new Map<
    string,
    {
      name: string;
      signature: string;
      path: unknown;
      model: string;
      changedRetry: boolean;
    }
  >();
  let previous: { name: string; signature: string; failed: boolean; model: string; edited?: string } | undefined;
  const seen = new Set<string>();
  const bump = (model: string, key: string) => {
    add(counts, key);
    byModel[model] ??= {};
    add(byModel[model], key);
  };
  for (const message of page.messages) {
    if (message.role === 'user') {
      previous = undefined;
      add(counts, 'unmatchedCalls', pending.size);
      pending.clear();
      seen.clear();
    }
    if (message.role === 'assistant') {
      const id = message.meta?.transcript?.modelId;
      // A thread's current route need not have served any particular call.
      const model = id && models.has(id) ? id : 'other';
      for (const call of message.toolCalls ?? []) {
        const name = toolBucket(call.name);
        bump(model, `calls.${name}`);
        bump(model, 'calls');
        const key = signature(call);
        const path = call.arguments?.file_path;
        if (name === 'read' && previous?.edited && [path].flat().includes(previous.edited))
          bump(previous.model, 'immediateRereads');
        if (searches.has(name)) {
          bump(model, 'searches');
          if (seen.has(key)) bump(model, 'repeatedSearches');
        } else if (!['read', 'list', 'todo'].includes(name)) seen.clear();
        const retry = !!previous?.failed && previous.model === model && previous.name === name && name !== 'other';
        const changedRetry = retry && previous?.signature !== key;
        if (retry) bump(model, changedRetry ? 'changedAfterError' : 'unchangedAfterError');
        previous = undefined;
        pending.set(call.id, { name, signature: key, path, model, changedRetry });
      }
    }
    if (message.role !== 'tool') continue;
    const id = message.toolCallId;
    const call = id && pending.get(id);
    if (!id || !call) {
      add(counts, 'unmatchedResults');
      previous = undefined;
      continue;
    }
    pending.delete(id);
    const { model, name, path } = call;
    const failed = message.toolKind === 'error';
    const success = message.toolKind === 'normal';
    if (failed || success) {
      bump(model, 'completed');
      bump(model, `completed.${name}`);
    }
    if (failed) {
      bump(model, `errors.${name}`);
      bump(model, 'errors');
    }
    if (message.toolKind === 'skipped') bump(model, 'skipped');
    if (success && searches.has(name)) seen.add(call.signature);
    if ((failed || success) && call.changedRetry) bump(model, 'changedRetryCompleted');
    if (success && call.changedRetry) bump(model, 'changedRetrySuccess');
    const edited = success && name === 'edit' && typeof path === 'string' ? path : undefined;
    if (edited) bump(model, 'successfulPathEdits');
    previous = { name, signature: call.signature, failed, model, edited };
  }
  add(counts, 'unmatchedCalls', pending.size);
  add(counts, 'messagesSampled', page.messages.length);
  add(counts, 'messagesOutsideSample', page.messageCount - page.messages.length);
  add(counts, 'compactions', compactions);
  sample.sessions++;
}

export async function readQualityPage(call: Reader, thread: Thread, sample: QualitySample) {
  const page = await call('thread/modelMessages/list', { threadId: thread.id, start: 0, limit: 100 });
  const { messages, messageCount } = page as Page;
  if (!Array.isArray(messages) || !Number.isSafeInteger(messageCount) || messageCount < messages.length) {
    throw Error('Invalid model message page');
  }
  measurePage(sample, { messages, messageCount }, thread.compactCount);
}

/** Direct desktop only. Read one page at a time, never ask for tool output separately. */
export async function readUsageQuality(call: Reader, signal: AbortSignal): Promise<QualitySample> {
  const sample = qualitySample();
  signal.throwIfAborted();
  const threads = idleThreads(await call('thread/list', { limit: 100 }), 10);
  for (const thread of threads) {
    signal.throwIfAborted();
    // Merge only complete pages. A thread can disappear or return incompatible data.
    const page = qualitySample();
    try {
      await readQualityPage(call, thread, page);
    } catch {
      sample.unavailable++;
      continue;
    }
    sample.sessions++;
    for (const [key, n] of Object.entries(page.counts)) add(sample.counts, key, n);
    for (const [model, counts] of Object.entries(page.byModel)) {
      sample.byModel[model] ??= {};
      for (const [key, n] of Object.entries(counts)) add(sample.byModel[model], key, n);
    }
  }
  signal.throwIfAborted();
  return sample;
}

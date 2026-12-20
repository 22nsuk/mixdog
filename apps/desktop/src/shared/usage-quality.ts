// A bounded model-message sample. Only known identifiers and counts survive a page.
const tools = new Set(
  'read grep find glob code_graph list shell apply_patch edit agent explore todo task Skill load_tool web_search web_fetch git browser browser_devtools github visualize tidy computer worktree'.split(
    ' '
  )
);
const searches = new Set(['grep', 'glob', 'find', 'code_graph']);
const models = new Set(['claude-mythos-5-2', 'claude-opus-5-5', 'claude-haiku-5-5', 'gpt-6.2-sol', 'gpt-6.3-astra']);

// Only the display bucket is normalized. Never aggregate or persist the route key.
export function modelBucket(id?: string) {
  const normalized = id?.trim().toLowerCase();
  if (!normalized) return 'unknown';
  const leaf = normalized.slice(normalized.lastIndexOf('/') + 1);
  return models.has(leaf) ? leaf : 'other';
}

type Transcript = { provider?: string; modelId?: string };
export function routeKey(transcript?: Transcript) {
  const { provider, modelId } = transcript ?? {};
  if (provider?.trim() && modelId?.trim()) return JSON.stringify([provider, modelId]);
}

export const toolBucket = (name: string) => (tools.has(name) ? name : 'other');
type Counts = Record<string, number>;
function group() {
  return { counts: {} as Counts, byModel: {} as Record<string, Counts> };
}
type Group = ReturnType<typeof group>;
export type QualityOptions = { since?: number; position?: 'first' | 'latest' };
export function qualitySample() {
  return {
    sessions: 0,
    unavailable: 0,
    ...group(),
    legacy: group(),
  };
}
export type QualitySample = ReturnType<typeof qualitySample>;

type Call = { id: string; name: string; arguments?: Record<string, unknown> };
type Message = {
  role: string;
  toolCalls?: Call[];
  toolCallId?: string;
  toolKind?: string;
  meta?: { transcript?: Transcript };
  toolMeta?: { code?: string; exitCode?: number; delivered?: unknown };
};
// start is the index of the first message; a page without it starts the context.
type Page = { messages: Message[]; messageCount: number; start?: number };
type Thread = {
  id: string;
  createdAt?: string | number;
  compactCount?: number;
  working?: boolean;
  agentWorking?: boolean;
  leadWorking?: boolean;
  status?: { type?: string };
};
type Reader = (method: string, params: object) => Promise<unknown>;

function createdAt(value: string | number | undefined) {
  if (value == null || String(value).trim() === '') return Number.NaN;
  const ms = Number(value);
  return Number.isFinite(ms) ? ms : Date.parse(String(value));
}

export function idleThreads(list: unknown, limit: number, since = 0, before = Infinity) {
  return (list as { data: Thread[] }).data
    .filter(
      (t) =>
        !t.working &&
        !t.agentWorking &&
        !t.leadWorking &&
        t.status?.type !== 'active' &&
        (!since || createdAt(t.createdAt) >= since) &&
        (before === Infinity || createdAt(t.createdAt) < before)
    )
    .slice(0, limit);
}

function add(counts: Counts, key: string, n = 1) {
  counts[key] = (counts[key] ?? 0) + n;
}

// JSON object order does not change the arguments. Array order matters.
function signature(valueToCompare: unknown) {
  return JSON.stringify(valueToCompare, (_, value) =>
    value && typeof value === 'object' && !Array.isArray(value)
      ? Object.fromEntries(
          Object.keys(value)
            .sort()
            .map((key) => [key, value[key]])
        )
      : value
  );
}

type Attempt = {
  id: string;
  name: string;
  key: string;
  path: unknown;
  model: string;
  group: Group;
  failed?: boolean;
  edited?: string;
  rereadUnknown?: boolean;
  args?: Call['arguments'];
  followup?: Relation;
};

function bump({ group, model }: Attempt, key: string) {
  add(group.counts, key);
  group.byModel[model] ??= {};
  add(group.byModel[model], key);
}

// Match the browser tool's resolve_input envelopes for comparison only.
// Exact retries still compare the original arguments.
function browserInput(args: Record<string, unknown>): Record<string, unknown> | undefined {
  if (!('input' in args)) return args;
  if (Object.keys(args).some((key) => key !== 'action' && key !== 'input')) return;
  let input = args.input;
  if (typeof input === 'string') {
    if (!input.trimStart().startsWith('{')) return;
    try {
      input = JSON.parse(input.trim());
    } catch {
      return;
    }
  }
  if (input === null) return {};
  if (typeof input === 'object' && !Array.isArray(input)) return input as Record<string, unknown>;
}

// A different call to the same tool is evidence of a follow-up only. Compare
// literal targets locally, without guessing what a command or a sequence did.
type Relation = 'sameTarget' | 'stateCheck' | 'differentAction' | 'differentTarget' | 'unknownTarget';
function relation(before: Attempt, after: Attempt): Relation {
  const a = before.args ?? {};
  const b = after.args ?? {};
  const name = after.name;
  const action = typeof b.action === 'string' ? b.action : '';
  const known = (value: unknown) => typeof value === 'string' && !!value.trim();
  const compare = (x: unknown, y: unknown): Relation => {
    if (!known(x) || !known(y)) return 'unknownTarget';
    return x === y ? 'sameTarget' : 'differentTarget';
  };
  if (name === 'browser' || name === 'browser_devtools' || name === 'computer' || name === 'task') {
    if (!known(a.action) || !known(b.action)) return 'unknownTarget';
    const left = name === 'browser' ? browserInput(a) : (a.input as Record<string, unknown> | undefined);
    const right = name === 'browser' ? browserInput(b) : (b.input as Record<string, unknown> | undefined);
    if (name === 'browser' && (!left || !right)) return 'unknownTarget';
    if (a.action !== b.action) {
      if (name === 'browser' && ['snapshot', 'status', 'list_tabs', 'locate', 'read', 'wait'].includes(action))
        return 'stateCheck';
      if (name === 'computer' && ['list', 'diagnose', 'capture', 'verify'].includes(action)) return 'stateCheck';
      if (name === 'task' && ['read', 'list', 'wait'].includes(action)) return 'stateCheck';
      return 'differentAction';
    }
    if (name === 'task') return compare(a.task_id, b.task_id);
    if (name === 'computer' && action === 'capture') {
      return compare(left?.window_id ?? a.window_id, right?.window_id ?? b.window_id);
    }
    if (name === 'browser') {
      const tab = compare(left?.tab, right?.tab);
      if (tab !== 'sameTarget') return tab;
      if (['snapshot', 'status', 'close_tab'].includes(action)) return tab;
      if (['click', 'fill', 'hover', 'type', 'select', 'upload', 'scroll'].includes(action)) {
        const target = (input?: Record<string, unknown>) => {
          if (input?.target == null) return known(input?.ref) ? signature(['ref', input?.ref]) : undefined;
          const value = input.target as Record<string, unknown>;
          if (input.ref != null || ![value.role, value.name, value.selector].some(known)) return;
          return signature(['target', value]);
        };
        return compare(target(left), target(right));
      }
      if (b.action === 'navigate') return compare(left?.url, right?.url);
    }
    return 'unknownTarget';
  }
  if (name === 'edit' || name === 'read') {
    if (a.op !== b.op) return 'differentAction';
    return compare(a.file_path, b.file_path);
  }
  if (name === 'shell') {
    if (a.cwd !== b.cwd) return 'differentTarget';
    return compare(a.command, b.command);
  }
  return 'unknownTarget';
}

// The edit tool takes file_path, or path when file_path is missing or empty.
function editPath(args: Call['arguments']) {
  for (const key of ['file_path', 'path']) {
    const value = args?.[key];
    if (typeof value === 'string' && value) return value;
  }
}

// Public read batches can mix paths and ranges. Legacy path batches also
// accept a path key inside each range. Never infer a path from other fields.
function readPaths({ name, args }: Attempt): string[] {
  if (name !== 'read' || !args || typeof args !== 'object' || ('file_path' in args && 'path' in args)) return [];
  const legacy = 'path' in args;
  const targets = legacy ? args.path : args.file_path;
  if (typeof targets === 'string') return [targets];
  if (!Array.isArray(targets)) return [];
  return targets.flatMap((entry) => {
    if (typeof entry === 'string') return [entry];
    const path = legacy ? (entry?.path ?? entry?.file_path) : entry?.file_path;
    return typeof path === 'string' ? [path] : [];
  });
}

// A normal read says the call returned, not which targets it delivered: the tool skips files
// over its per-call limit and answers a missing path normally. Only its own record of the
// requested literals it delivered shows that a path was read.
function deliveredPaths({ toolMeta }: Message) {
  if (toolMeta?.code === 'read_targets' && Array.isArray(toolMeta.delivered)) return toolMeta.delivered as unknown[];
}

function followupResult(call: Attempt, message?: Message) {
  if (!call.followup) return;
  if (message?.toolKind !== 'normal' && message?.toolKind !== 'error') {
    bump(call, 'followupUnknownResult');
    return;
  }
  bump(call, 'changedPairCompleted');
  if (message.toolKind === 'normal') bump(call, 'changedPairNormal');
  // Report shell facts for every changed pair, even if the command itself
  // changed. They describe the second call only.
  if (call.followup === 'sameTarget') {
    bump(call, message.toolKind === 'error' ? 'sameTargetErrors' : 'sameTargetNormal');
  }
  if (call.name === 'shell' && message.toolKind === 'normal') {
    const meta = message.toolMeta;
    if (meta?.code === 'shell_background' || meta?.code === 'shell_queued') {
      bump(call, meta.code === 'shell_queued' ? 'shellQueued' : 'shellBackground');
    } else if (meta?.code === 'shell_exit' && Number.isInteger(meta.exitCode)) {
      bump(call, meta.exitCode === 0 ? 'shellExitZero' : 'shellExitNonzero');
    } else {
      bump(call, 'followupUnknownResult');
    }
  }
}

// Match adjacent assistant batches, independent of result order. Reserve exact repeats
// first. Only a single remaining failure and a single candidate can imply a correction.
function matchRetries(previous: Attempt[], current: Attempt[]) {
  const remaining = new Map<string, Attempt[]>();
  const exact = new Map<string, Attempt[]>();
  for (const call of current) {
    if (call.name === 'other') continue;
    const matches = exact.get(call.key) ?? [];
    matches.push(call);
    exact.set(call.key, matches);
  }
  for (const failed of previous) {
    if (!failed.failed || failed.name === 'other') continue;
    const same = exact.get(failed.key)?.pop();
    if (same) {
      bump(same, 'unchangedAfterError');
      continue;
    }
    const errors = remaining.get(failed.name) ?? [];
    errors.push(failed);
    remaining.set(failed.name, errors);
  }
  if (!remaining.size) return;
  const unmatched = [...exact.values()].flat();
  for (const [name, errors] of remaining) {
    const candidates = unmatched.filter((call) => call.name === name);
    if (!candidates.length) continue;
    const [retry] = candidates;
    if (errors.length !== 1 || candidates.length !== 1 || previous.some((call) => call.key === retry.key)) {
      for (const error of errors) bump(error, 'ambiguousRetries');
      continue;
    }
    retry.followup = relation(errors[0], retry);
    bump(retry, retry.followup);
    bump(retry, 'changedAfterError');
  }
}

export function measurePage(sample: QualitySample, page: Page, compactions = 0) {
  const { counts } = sample;
  const pending = new Map<string, Attempt>();
  let previous: Attempt[] = [];
  let editsToReread: Attempt[] = [];
  let previousId: string | undefined;
  const seen = new Set<string>();
  let searchableBatch = false;
  // A sample can stop before the context does. An edit whose next batch lies beyond it, or
  // whose matching read has no result in it, was observed neither as reread nor as left alone.
  const finishBatch = (cut = false) => {
    const unseen = cut ? [...pending.values()].flatMap(readPaths) : [];
    for (const call of pending.values()) {
      bump(call, 'unmatchedCalls');
      followupResult(call);
    }
    pending.clear();
    for (const edit of editsToReread) {
      if (edit.edited && unseen.includes(edit.edited)) bump(edit, 'rereadUnobserved');
      else if (edit.rereadUnknown) bump(edit, 'rereadUnknownResult');
    }
    if (cut) for (const edit of previous) if (edit.edited) bump(edit, 'rereadUnobserved');
    editsToReread = [];
  };
  for (const message of page.messages) {
    if (message.role === 'user') {
      finishBatch();
      previous = [];
      seen.clear();
    }
    if (message.role === 'assistant') {
      if (pending.size) previous = [];
      finishBatch();
      const id = routeKey(message.meta?.transcript);
      const model = modelBucket(message.meta?.transcript?.modelId);
      const current: Attempt[] = (message.toolCalls ?? []).map((call) => {
        const name = toolBucket(call.name);
        const group = name === 'git' || name === 'github' ? sample.legacy : sample;
        return {
          id: call.id,
          name,
          key: signature([call.name, call.arguments]),
          args: call.arguments,
          path: editPath(call.arguments),
          model,
          group,
        };
      });
      if (id && id === previousId) {
        matchRetries(previous, current);
        editsToReread = previous.filter((call) => call.edited);
      } else {
        seen.clear();
      }
      for (const call of current) {
        bump(call, `calls.${call.name}`);
        bump(call, 'calls');
        if (searches.has(call.name)) {
          bump(call, 'searches');
          if (seen.has(call.key)) bump(call, 'repeatedSearches');
        }
        pending.set(call.id, call);
      }
      searchableBatch = current.every(({ name }) => searches.has(name) || ['read', 'list', 'todo'].includes(name));
      if (!searchableBatch) seen.clear();
      previous = current;
      previousId = id;
    }
    if (message.role !== 'tool') continue;
    const id = message.toolCallId;
    const call = id && pending.get(id);
    if (!id || !call) {
      add(counts, 'unmatchedResults');
      previous = [];
      continue;
    }
    pending.delete(id);
    const { name, path } = call;
    call.failed = message.toolKind === 'error';
    followupResult(call, message);
    const success = message.toolKind === 'normal';
    if (call.failed || success) {
      bump(call, 'completed');
      bump(call, `completed.${name}`);
    }
    if (call.failed) {
      bump(call, `errors.${name}`);
      bump(call, 'errors');
    }
    if (message.toolKind === 'skipped') bump(call, 'skipped');
    if (success && searches.has(name) && searchableBatch) seen.add(call.key);
    if (success && name === 'read' && editsToReread.length) {
      const paths = readPaths(call);
      const delivered = deliveredPaths(message);
      editsToReread = editsToReread.filter((edit) => {
        if (!edit.edited || !paths.includes(edit.edited)) return true;
        if (delivered?.includes(edit.edited)) {
          bump(edit, 'immediateRereads');
          return false;
        }
        if (!delivered) edit.rereadUnknown = true;
        return true;
      });
    }
    if (success && name === 'edit' && typeof path === 'string' && path) {
      const op = call.args?.op;
      if (op === 'move') bump(call, 'successfulPathMoves');
      else if (op === 'delete') bump(call, 'successfulPathDeletes');
      else if (op == null || op === 'overwrite') {
        call.edited = path;
        bump(call, 'successfulPathEdits');
      }
    }
  }
  finishBatch((page.start ?? 0) + page.messages.length < page.messageCount);
  add(counts, 'messagesSampled', page.messages.length);
  add(counts, 'messagesOutsideSample', page.messageCount - page.messages.length);
  add(counts, 'compactions', compactions);
  sample.sessions++;
}

export async function readQualityPage(
  call: Reader,
  thread: Thread,
  position: QualityOptions['position'] = 'first',
  signal?: AbortSignal
) {
  const read = async (start: number, limit: number) => {
    signal?.throwIfAborted();
    const page = (await call('thread/modelMessages/list', { threadId: thread.id, start, limit })) as Page;
    const { messages, messageCount } = page;
    if (
      !Array.isArray(messages) ||
      !Number.isSafeInteger(messageCount) ||
      messageCount < start ||
      messages.length !== Math.min(limit, messageCount - start)
    )
      throw Error('Invalid model message page');
    return { messages, messageCount, start };
  };
  if (position === 'first') return read(0, 100);
  // thread/list includes display items. Only the model-message endpoint has the right count.
  const size = await read(0, 0);
  if (!size.messageCount) return size;
  const page = await read(Math.max(0, size.messageCount - 100), 100);
  if (page.messageCount !== size.messageCount) throw Error('Model context changed during sampling');
  return page;
}

export function mergeCounts(target: Counts, source: Counts) {
  for (const [key, n] of Object.entries(source)) add(target, key, n);
}

function merge(target: Group, source: Group) {
  mergeCounts(target.counts, source.counts);
  for (const [model, counts] of Object.entries(source.byModel)) {
    target.byModel[model] ??= {};
    mergeCounts(target.byModel[model], counts);
  }
}

export function mergeQualitySample(target: QualitySample, source: QualitySample) {
  target.sessions += source.sessions;
  target.unavailable += source.unavailable;
  merge(target, source);
  merge(target.legacy, source.legacy);
}

/** Direct desktop only. Read one bounded sample at a time, never request tool output separately. */
export async function readUsageQuality(
  call: Reader,
  signal: AbortSignal,
  options: QualityOptions = {}
): Promise<QualitySample> {
  const sample = qualitySample();
  signal.throwIfAborted();
  const threads = idleThreads(await call('thread/list', { limit: 100 }), 10, options.since);
  for (const thread of threads) {
    signal.throwIfAborted();
    const page = qualitySample();
    try {
      measurePage(page, await readQualityPage(call, thread, options.position, signal), thread.compactCount);
    } catch {
      signal.throwIfAborted();
      sample.unavailable++;
      continue;
    }
    mergeQualitySample(sample, page);
  }
  signal.throwIfAborted();
  return sample;
}

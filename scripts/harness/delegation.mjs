// Neither model text nor user-defined identifiers enter a report.
import { createHash } from 'node:crypto';
import { createReadStream, readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { shortTaskIdOf, wholeTaskId } from '../../packages/protocol-client/src/shared/task-id.mjs';
import { effectiveCall } from './usage-quality.ts';

const workers = new Set(['worker', 'advanced-worker-2', 'senior-worker-2', 'heavy-worker', 'front-worker']);
const clean = (value) => (typeof value === 'string' ? value.trim() : '');

// Match mixdog-agent's scope::normalize_agent_name for the roles reported here.
function roleOf(name) {
  const id = clean(name)
    .toLowerCase()
    .replace(/[\s_]+/g, '-');
  if (id === 'review') return 'reviewer';
  if (id === 'heavy' || id === 'heavyworker') return 'heavy-worker';
  return workers.has(id) || id === 'reviewer' || id === 'advisor' ? id : 'other';
}

function counters() {
  return {
    runs: 0,
    completed: 0,
    interrupted: 0,
    elapsedMs: 0,
    uncachedInput: 0,
    cachedRead: 0,
    output: 0,
    tools: 0,
    edits: 0,
    shellWriteHints: 0,
    cancelledTests: 0,
    laterTests: 0,
    spawn: 0,
    send: 0,
  };
}

function request() {
  return {
    runs: 0,
    elapsedMs: 0,
    uncachedInput: 0,
    cachedRead: 0,
    output: 0,
    tools: 0,
    edits: 0,
    shellWriteHints: 0,
    workerCalls: 0,
    reviews: 0,
    reviewerFollowups: 0,
    advice: 0,
    other: 0,
    firstWorkerCall: null,
    editsBeforeWorker: null,
    editsBeforeReview: null,
    writesAwaitingAdvice: 0,
    shellHintsAwaitingAdvice: 0,
  };
}

export function sample({ details = false } = {}) {
  const report = {
    sessions: 0,
    unavailable: 0,
    outsideRequestRuns: 0,
    unmatchedCalls: 0,
    untrackedAdvice: 0,
    failedDelegations: 0,
    roles: {},
    requests: [],
  };
  if (details)
    report.details = {
      incompleteRequests: 0,
      agentTasks: { started: 0, fromText: 0, terminal: 0, noStart: 0, conflicts: 0 },
      testCancellations: { requests: 0, confirmed: 0, followedByTest: 0, sameBatch: 0, sameCommand: 0 },
    };
  return report;
}

// These can include a test fixture, a dry run, or a quoted command. Never count them as edits.
const writeHint =
  /\b(?:writeFile(?:Sync)?|write_text|write_bytes|writeAll\w*|set-content|add-content|out-file|copy-item|move-item|remove-item|appendFile(?:Sync)?|git apply)\b|\bopen\([^,\n]{1,180},\s*['"][wax]/i;
const testHint =
  /\b(?:playwright\s+test|(?:npm|pnpm|cargo|node)\s+(?:run\s+)?(?:--)?test\b|pytest|unittest|nextest)\b/i;

// mixdog-tools accepts legacy type and infers spawn for an agent with a brief.
function agentAction(args) {
  if (args.action != null || args.type != null) return args.action ?? args.type;
  if (clean(args.agent) && [args.prompt, args.message, args.file].some(clean)) return 'spawn';
}

// Only the acknowledgement before the blank line belongs to the tool.
function acknowledgement(content) {
  return typeof content === 'string' ? content.split(/\r?\n\r?\n/, 1)[0] : '';
}

const terminalStatus = (status) => ['completed', 'cancelled', 'failed'].includes(status);

// render_task puts the status directly below the ID, before diagnostics and quoted results.
function taskCard(ack) {
  const match = /^agent task: (\S+)(?:\r?\nstatus: (\S+)(?=\r?\n|$))?/.exec(ack);
  return { task: match?.[1], status: match?.[2] };
}

// Only older records lack agentTaskIds. An empty list is affirmative evidence
// that this call started no jobs, even if it sent an accepted message.
function agentStarts(body, printed) {
  if (!Array.isArray(body.agentTaskIds)) {
    if (body.toolKind === 'normal' && printed) return { tasks: [printed], source: 'text' };
    return { tasks: [], source: 'missing' };
  }
  const tasks = [...new Set(body.agentTaskIds.map(clean).filter(Boolean))];
  return { tasks, source: tasks.length ? 'ids' : 'empty', conflict: !!printed && !tasks.includes(printed) };
}

function cancelsTask(call) {
  const action = call.arguments?.action;
  return call.name === 'task' && typeof action === 'string' && action.toLowerCase() === 'cancel';
}

// Resolve call-time identities (fresh assignments and shortened task IDs).
// Dispatches and terminal effects still take place in receipt order.
function indexResults(events) {
  const calls = new Map();
  const results = new WeakMap();
  for (const e of events) {
    if (e.k !== 'item' || e.form !== 'message') continue;
    const body = e.body.inline;
    if (e.role === 'assistant') {
      for (const wire of body.toolCalls ?? []) {
        const call = effectiveCall(wire);
        if (call.name === 'agent' || cancelsTask(call)) calls.set(wire.id, wire);
      }
    } else if (e.role === 'tool' && calls.has(body.toolCallId)) {
      results.set(calls.get(body.toolCallId), body);
      calls.delete(body.toolCallId);
    }
  }
  return results;
}

function agentRequest(args, tags, batch, result, order) {
  const action = agentAction(args);
  const ack = acknowledgement(result?.content);
  const success = result?.toolKind === 'normal';
  const card = taskCard(ack);
  const starts = (action === 'spawn' || action === 'send') && result ? agentStarts(result, card.task) : undefined;
  const operation = success && !starts?.conflict && /^type: (spawn|send)$/m.exec(ack)?.[1];
  const fresh = starts?.tasks.length > 0 && operation === 'spawn';
  const closed = success && (action === 'close' || action === 'cancel') && /^agent close: ok(?:\r?\n|$)/.test(ack);
  // resolve_bound checks the selected value for a session ID before looking up a tag.
  const selector = clean(args.tag || args.sessionId);
  const session = selector.startsWith('sess_') ? selector : '';
  const tag = session ? '' : selector;
  // Every actual creation starts a distinct assignment, even for the same
  // tag and role. Capture it in call order before replies can move the tag.
  const owner = tags.get(tag);
  if (tag && fresh) batch.set(tag, { tag });
  const assignment = batch.get(tag) ?? owner;

  if (closed) batch.delete(tag);
  return {
    action,
    order,
    tag,
    session,
    owner,
    assignment,
    fresh,
    closed,
    card,
    operation,
    starts,
    task: clean(args.task_id),
    agent: clean(args.agent),
  };
}

function agentReceipt(request, content, tasks) {
  const ack = request.starts?.conflict ? '' : acknowledgement(content);
  const { action, tag, session } = request;
  if (action === 'close' || action === 'cancel') {
    if (!request.closed) return;
    return {
      closed: true,
      session: /^sessionId: (\S+)/m.exec(ack)?.[1] || session,
      task: /^task_id: (\S+)/m.exec(ack)?.[1] || (!tag && !session ? request.task : ''),
    };
  }
  // render_task / render_queued append an optional session ID to a free-form tag.
  const task = request.starts?.conflict ? undefined : request.card.task;
  const queued = /^agent message queued(?:\r?\n|$)/.test(ack);
  const target = task || queued ? /^target: (.+)$/m.exec(ack)?.[1] : undefined;
  const split = target?.lastIndexOf(' ') ?? -1;
  const knownTag = tasks.get(task)?.tag || tag;
  const suffix = split > 0 && target !== knownTag ? target.slice(split + 1) : '';
  const id = suffix.startsWith('sess_') ? suffix : '';
  const reportedAgent = clean(/^agent: (.+)$/m.exec(ack)?.[1]);
  // A job view reports the original operation (even "type: spawn").
  // A known ID can settle the job. Learning its session also requires a target line.
  const label = id ? target.slice(0, split) : target;
  const reportedTag = label && label !== '-' ? label : '';
  if (action === 'status' || action === 'read') {
    if (!task || !tasks.has(task) || (request.task && request.task !== task)) return;
    return { observed: true, task, session: id, tag: reportedTag, agent: reportedAgent, operation: request.operation };
  }
  return {
    tag: tag || reportedTag,
    session: session || id,
    agent: (queued && reportedAgent) || ((action === 'spawn' || request.fresh) && request.agent),
  };
}

// A tag names one assignment at a time. Tasks keep that assignment even after
// the tag moves. A session's role survives release and never owns a tag by itself.
class Assignments {
  tags = new Map();
  sessionRoles = new Map();
  tasks = new Map();
  unsettled = new Set();
  closedThrough = new Map();
  terminal = new Set();
  started = new Set();

  constructor(names) {
    this.names = names;
  }

  record({ tasks, source, conflict }, counts) {
    if (conflict) counts.conflicts++;
    if (source === 'empty') counts.noStart++;
    for (const id of tasks) {
      if (this.started.has(id)) continue;
      this.started.add(id);
      counts.started++;
      if (source === 'text') counts.fromText++;
    }
  }

  settle(id) {
    this.terminal.add(id);
    this.unsettled.delete(id);
  }

  // Only a terminal or explicit task close settles the ID itself. Match
  // indirect closes against the best assignment known at each edit: a later
  // card can disprove a provisional session match without reviving a closed ID.
  awaitingAdvice() {
    for (const id of this.unsettled) {
      const { assignment, tag, order } = this.tasks.get(id);
      if (assignment.role !== 'advisor' || assignment.released) continue;
      if (this.closedThrough.get(tag) > order || this.closedThrough.get(assignment.session) > order) continue;
      return true;
    }
    return false;
  }

  observe({ task, session, tag, agent, operation }) {
    const job = this.tasks.get(task);
    if (tag && job.tag && job.tag !== tag) return;
    // A fresh job can have a tag and a role before it has a session. Keep
    // its identity separate from the previous assignment throughout setup.
    if (job.provisional && operation === 'spawn' && tag && agent && (!session || session !== job.assignment.session)) {
      job.assignment = { tag, role: roleOf(agent) };
      job.provisional = false;
    }
    if (session && job.assignment.session && session !== job.assignment.session) return;
    if (session && operation) job.provisional = false;
    this.identify(job.assignment, session, agent);
    this.indexJob(task, job, !job.assignment.session || session ? tag : '');
  }

  // Task names outlive live bindings. A late card may supply either part
  // of the identity of a job which a previous close already cancelled.
  indexJob(task, job, tag) {
    if (tag) job.tag = tag;
    this.names?.register(task, tag);
  }

  identify(assignment, session, agent) {
    if (!assignment || !session || (assignment.session && assignment.session !== session)) return;
    assignment.session = session;
    // A diagnostic card can fill a missing role for future sends. It does
    // not dispatch, acquire a tag, or reopen a completed task.
    assignment.role ??= this.sessionRoles.get(session) ?? (agent ? roleOf(agent) : undefined);
    if (assignment.role && !this.sessionRoles.has(session)) this.sessionRoles.set(session, assignment.role);
  }

  assign(request, { tag, session, agent }) {
    const { owner, assignment: target, fresh } = request;
    const role = agent ? roleOf(agent) : (this.sessionRoles.get(session) ?? target?.role ?? owner?.role);
    const compatible =
      target && (!target.session || !session || target.session === session) && (!target.role || target.role === role);
    const assignment = compatible ? target : { tag };
    if (role) assignment.role = role;
    this.identify(assignment, session || assignment.session);
    // A late acknowledgement still counts as a dispatch but cannot reopen
    // the assignment a successful close already retired in this batch.
    this.track(request, assignment, session);
    if (assignment.released) return role ?? 'other';
    // A direct receipt may supply a missing label, never replace a live owner.
    const canBind = request.session ? role && !this.tags.has(tag) : fresh || this.tags.get(tag) === owner;
    if (tag && canBind) this.tags.set(tag, assignment);
    return role ?? 'other';
  }

  track({ starts, tag, card, operation, order }, assignment, reportedSession) {
    for (const task of starts.tasks) {
      if (this.tasks.has(task)) continue;
      // A role match does not establish session identity. A hook can erase
      // the actual operation of either a spawn or a send.
      const provisional = !!tag && (card.task !== task || (!operation && !reportedSession));
      const job = { assignment, provisional, order };
      this.tasks.set(task, job);
      if (!this.terminal.has(task)) this.unsettled.add(task);
      this.indexJob(task, job, assignment.tag);
    }
  }

  // A post-tool hook can turn a real start into an error. Keep its job evidence
  // without letting the failed acknowledgement acquire or replace a tag.
  failedStart(request) {
    const { starts, assignment, session, tag, action, agent } = request;
    if (!starts.tasks.length) return;
    const role = action === 'spawn' && agent ? roleOf(agent) : (this.sessionRoles.get(session) ?? assignment?.role);
    const target = assignment && assignment.role === role ? assignment : { tag, session, role };
    this.track(request, target);
  }

  close(request, { session, task }) {
    // A mixed close may report a separate cancelled task, even for another session.
    if (task) this.unsettled.delete(task);
    // The earlier tag owner of an unconfirmed start is not proof of which
    // session a task-only close released. An explicit session still resolves it.
    const job = this.tasks.get(task);
    const jobOwner = job?.provisional ? undefined : job?.assignment;
    const owner = request.tag || request.session ? request.assignment : jobOwner;
    const resolved = session || owner?.session;
    this.identify(owner, resolved);
    // cancel_session_tasks covers both the requested assignment and confirmed
    // session work. JobBoard can suppress cancellation notices on an owner close.
    const released = (assignment) => (resolved ? assignment.session === resolved : assignment === owner);
    if (owner && released(owner)) owner.released = true;
    for (const [tag, assignment] of this.tags) {
      if (!released(assignment)) continue;
      assignment.released = true;
      this.tags.delete(tag);
    }
    // cancel_session_tasks matches the requested tag independently of the
    // resolved session. A later call can reuse the tag before this reply.
    if (session) {
      for (const key of [session, request.tag]) {
        if (key) this.closedThrough.set(key, Math.max(request.order, this.closedThrough.get(key) ?? 0));
      }
    }
  }

  // Replay the session's task board even when its dispatches are outside
  // the Lead sample. A child session can have its own conflicting job tags.
  receive(request, result) {
    const { action, starts, card } = request;
    if (!starts && !['close', 'cancel', 'status', 'read'].includes(action)) return;
    if (result.toolKind !== 'normal') {
      if (!starts) return;
      this.failedStart(request);
      return { action, starts, failed: true };
    }
    const receipt = agentReceipt(request, result.content, this.tasks);
    if (!receipt) return;
    if (receipt.observed) {
      this.observe(receipt);
      if (terminalStatus(card.status)) this.settle(receipt.task);
      return;
    }
    if (receipt.closed) return this.close(request, receipt);
    const role = this.assign(request, receipt);
    if (terminalStatus(card.status) && starts.tasks.includes(card.task)) this.settle(card.task);
    return { action, starts, role };
  }
}

function recordDispatch(report, entry, agents, { action, starts, role, failed }) {
  if (report.details) agents.record(starts, report.details.agentTasks);
  if (failed) {
    report.failedDelegations++;
    return;
  }
  if (role === 'advisor' && starts.source === 'missing') report.untrackedAdvice++;
  report.roles[role] ??= counters();
  report.roles[role][action]++;
  const { row } = entry;
  if (!row) return;
  if (workers.has(role)) row.workerCalls++;
  else if (role === 'reviewer') {
    row.reviews++;
    if (action === 'send') row.reviewerFollowups++;
  } else if (role === 'advisor') row.advice++;
  else row.other++;
  return role;
}

// First dispatch positions depend on call order, even when parallel results arrive in reverse.
function measurePositions(calls) {
  for (const { row, edit, role } of calls) {
    row.tools++;
    if (edit) row.edits++;
    if (workers.has(role)) {
      row.firstWorkerCall ??= row.tools;
      row.editsBeforeWorker ??= row.edits;
    } else if (role === 'reviewer') row.editsBeforeReview ??= row.edits;
  }
}

// Task lookup spans shell IDs and agent tags. A worker close leaves its jobs
// on the board. A later unique lookup is stronger evidence than a guessed TTL.
class TaskNames {
  ids = new Set();
  // A missing key accepts the next candidate. null means multiple matches,
  // so another registration alone cannot establish a unique target.
  byName = new Map();

  add(name, id) {
    const previous = this.byName.get(name);
    this.byName.set(name, previous === undefined || previous === id ? id : null);
  }

  register(id, tag) {
    if (tag) this.add(tag, id);
    if (this.ids.has(id)) return;
    this.ids.add(id);
    this.add(id, id);
    const whole = wholeTaskId(id);
    if (!whole) return;
    for (let n = shortTaskIdOf(whole).length; n <= whole.length; n++) this.add(whole.slice(0, n), id);
  }

  // A result can identify its own call early. Only publish that resolution
  // for other calls when the result actually arrives.
  resolve(name, result) {
    const meta = result?.toolMeta;
    if (meta?.code === 'task-view' || meta?.code === 'task-completion') {
      const id = clean(meta.executionId);
      if (id) return id;
    }
    const ack = acknowledgement(result?.content);
    if (ack.startsWith(`Error: "${name}" names more than one task:`)) return null;
    if (ack === `Error: task not found: ${name}`) return undefined;
    return this.byName.get(name);
  }

  receive(call, result) {
    const id = clean(result.toolMeta?.executionId);
    if (id) this.register(id);
    if (call.name !== 'task') return;
    const name = clean(call.arguments?.task_id);
    if (!name) return;
    const target = this.resolve(name, result);
    if (target === undefined) this.byName.delete(name);
    else this.byName.set(name, target);
  }
}

// Call order answers "was another test requested?". Only a terminal event
// answers "was the job cancelled?". A cancel reply alone cannot establish that.
class TestRuns {
  jobs = new Map();
  pending = [];
  cancelled = false;

  constructor(stats, counts, names) {
    this.names = names;
    this.stats = stats;
    this.counts = counts;
  }

  reset() {
    this.pending = [];
    this.cancelled = false;
  }

  observe(entry, batch, result) {
    const { stats, counts } = this;
    const { call, selected } = entry;
    const args = call.arguments;
    if (counts && selected && cancelsTask(call)) {
      const job = this.jobs.get(this.names.resolve(clean(args.task_id), result));
      if (job) {
        counts.requests++;
        job.requested = true;
        this.pending.push({ job, batch });
      }
    }
    if (call.name !== 'shell' || !testHint.test(args?.command)) return;
    entry.test = true;
    if (selected) {
      if (this.cancelled) stats.laterTests++;
      for (const prior of this.pending) {
        counts.followedByTest++;
        if (prior.batch === batch) counts.sameBatch++;
        if (prior.job.command === args.command && prior.job.cwd === args.cwd) counts.sameCommand++;
      }
    }
    this.reset();
  }

  register(id, { command, cwd }) {
    this.jobs.set(id, { command, cwd });
  }

  settle(id, status, selected) {
    const job = this.jobs.get(id);
    if (!job) return;
    this.jobs.delete(id);
    if (status !== 'cancelled') return;
    if (selected) this.stats.cancelledTests++;
    if (job.requested) this.counts.confirmed++;
    this.cancelled = true;
  }
}

// Runs can overlap. Keep the summed counter, but subtract the union from the
// observed request span. Missing terminals cannot give a reliable last end.
function requestTiming(row, intervals, before, details) {
  let first,
    last,
    union = 0;
  const complete = intervals.length === row.runs && row.runs > 0;
  for (const [start, end] of intervals.sort(([a], [b]) => a - b)) {
    first ??= start;
    union += Math.max(0, end - Math.max(start, last ?? start));
    last = Math.max(last ?? end, end);
  }
  row.leadRunUnionMs = union;
  row.requestSpanMs = complete ? last - first : null;
  row.betweenLeadRunsMs = complete ? row.requestSpanMs - union : null;
  row.crossesBefore = !!row.crossesBefore || last >= before;
  if (!complete) details.incompleteRequests++;
}

export function measureSession(report, events, since, before) {
  const pending = new Map(),
    requestCalls = [];
  const names = report.details && new TaskNames();
  const agents = new Assignments(names);
  const header = events[0].header.inline;
  const lead = header.agent === 'lead';
  if (!lead && !header.parentSessionId) return;
  // User items (including execution notifications) can precede their run's start record.
  const starts = new Map();
  for (const e of events) {
    if (e.k === 'run' && e.phase === 'started' && e.at >= since && e.at < before) starts.set(e.rid, e.at);
  }
  if (!starts.size) return;
  const results = lead || report.details ? indexResults(events) : undefined;
  report.sessions++;
  const role = lead ? 'lead' : roleOf(header.agent);
  report.roles[role] ??= counters();
  const stats = report.roles[role];
  let totals = header;
  let agentOrder = 0;
  let active;
  const running = new Map();
  const timings = new Map();
  let row;
  const tests = new TestRuns(stats, report.details?.testCancellations, names);

  // A terminal task read consumes the same completion as a wake. It has no
  // surface, so match its full execution ID against the outstanding tasks.
  function settle(id, status, selected, surface) {
    if (!id || !terminalStatus(status)) return;
    if (!surface || surface === 'agent') agents.settle(id);
    if (!surface || surface === 'shell') tests.settle(id, status, selected);
  }

  for (const e of events) {
    if (e.k === 'run') {
      if (e.phase === 'started') {
        active = starts.has(e.rid) ? e.rid : undefined;
        if (!active) {
          if (report.details && row && e.at >= before) row.crossesBefore = true;
          continue;
        }
        running.set(active, row);
        stats.runs++;
        if (lead) {
          if (row) row.runs++;
          else report.outsideRequestRuns++;
        }
      } else if (running.has(e.rid) && ['completed', 'failed', 'interrupted'].includes(e.phase)) {
        const owner = running.get(e.rid);
        running.delete(e.rid);
        if (e.phase === 'completed') stats.completed++;
        if (e.phase === 'interrupted') stats.interrupted++;
        const start = starts.get(e.rid);
        const elapsed = Math.max(0, e.at - start);
        stats.elapsedMs += elapsed;
        if (owner) {
          owner.elapsedMs += elapsed;
          if (report.details && e.at >= start) timings.get(owner).push([start, e.at]);
        }
        if (active === e.rid) active = running.size ? [...running.keys()].at(-1) : undefined;
      }
    }
    if (e.k === 'meta') {
      const m = e.change.inline.set;
      if (m?.totalInputTokens === undefined) continue;
      if (active) {
        const owner = running.get(active);
        for (const [key, field] of [
          ['uncachedInput', 'totalUncachedInputTokens'],
          ['cachedRead', 'totalCachedReadTokens'],
          ['output', 'totalOutputTokens'],
        ]) {
          const delta = Math.max(0, (m[field] ?? 0) - (totals[field] ?? 0));
          stats[key] += delta;
          if (owner) owner[key] += delta;
        }
      }
      totals = m;
    }
    if (e.k !== 'item' || e.form !== 'message') continue;
    const b = e.body.inline;
    const selected = starts.has(e.turn);
    if (e.role === 'user') {
      const transcript = b.meta?.transcript;
      const queuedPrompt = transcript?.fromQueue === true && transcript.typed === true && e.turn !== active;
      if (lead && (e.op?.method === 'turn/start' || queuedPrompt)) {
        row = selected ? request() : null;
        if (row) {
          report.requests.push(row);
          if (report.details) timings.set(row, []);
        }
        tests.reset();
      }
      // A wake batch includes the first execution again in its list of completion spans.
      const batch = transcript?.completions;
      for (const x of Array.isArray(batch) && batch.length ? batch : [b.meta?.execution]) {
        if (x?.surface) settle(x.executionId ?? x.id, x.status, selected, x.surface);
      }
    }
    if (e.role === 'assistant') {
      const batch = new Map();
      for (const wire of b.toolCalls ?? []) {
        const call = effectiveCall(wire);
        const entry = { call, selected, row: selected ? row : null };
        if (results && call.name === 'agent')
          entry.agent = agentRequest(call.arguments ?? {}, agents.tags, batch, results.get(wire), ++agentOrder);
        pending.set(call.id, entry);
        if (entry.row) requestCalls.push(entry);
        if (selected) stats.tools++;
        tests.observe(entry, b, results?.get(wire));
      }
    }
    // Replay task state across the whole session. Only charge the originating call's window.
    if (e.role !== 'tool') continue;
    const entry = pending.get(b.toolCallId);
    if (b.toolMeta?.code === 'task-completion') {
      settle(clean(b.toolMeta.executionId), b.toolMeta.status, entry?.selected ?? selected);
    }
    if (!entry) continue;
    pending.delete(b.toolCallId);
    const { call, row: current } = entry;
    if (entry.agent) {
      const dispatch = agents.receive(entry.agent, b);
      if (lead && entry.selected && dispatch) entry.role = recordDispatch(report, entry, agents, dispatch);
    }
    names?.receive(call, b);
    if (entry.test && b.toolMeta?.executionId) tests.register(b.toolMeta.executionId, call.arguments);
    if (!entry.selected) continue;
    entry.edit = ['edit', 'write', 'apply_patch'].includes(call.name) && b.toolKind === 'normal';
    if (entry.edit) {
      stats.edits++;
      if (current && agents.awaitingAdvice()) current.writesAwaitingAdvice++;
    } else if (call.name === 'shell' && writeHint.test(call.arguments?.command)) {
      stats.shellWriteHints++;
      if (current) {
        current.shellWriteHints++;
        if (agents.awaitingAdvice()) current.shellHintsAwaitingAdvice++;
      }
    }
  }
  for (const entry of pending.values()) if (entry.selected) report.unmatchedCalls++;
  for (const id of agents.started) if (agents.terminal.has(id)) report.details.agentTasks.terminal++;
  for (const [request, intervals] of timings) requestTiming(request, intervals, before, report.details);
  measurePositions(requestCalls);
}

export function summarize({ requests, ...sample }, includeRows = false) {
  const count = (fn) => requests.filter(fn).length;
  const implementationRuns = Object.entries(sample.roles).reduce(
    (n, [role, r]) => n + (workers.has(role) ? r.completed : 0),
    0
  );
  return {
    ...sample,
    implementationRuns,
    requests: requests.length,
    withWorker: count((r) => r.workerCalls),
    reviewOnly: count((r) => r.reviews && !r.workerCalls && !r.advice && !r.other),
    withAdvisor: count((r) => r.advice),
    repeatedReview: count((r) => r.reviews > 1),
    reviewerReuse: count((r) => r.reviewerFollowups > 0),
    tenEdits: count((r) => r.edits >= 10),
    tenEditsWithoutWorker: count((r) => r.edits >= 10 && !r.workerCalls),
    ...(includeRows ? { rows: requests } : {}),
  };
}

// Current session log frame: sequence, byte count, two checksums, then a UTF-8 JSON record.
// Check framing and sequence. This is a sample reader, not the store's recovery or checksum verifier.
function logParts(dir) {
  return readdirSync(dir, { withFileTypes: true })
    .filter((f) => f.isFile() && /^log\.\d{6}$/.test(f.name))
    .map((f) => f.name)
    .sort();
}

// Session headers and HeaderChanges use the same mixdog-store JSON slot.
function readHeaderBlob(dir, { digest, bytes, mediaType }) {
  const hex = typeof digest === 'string' && /^sha256:([a-f0-9]{64})$/.exec(digest)?.[1];
  if (
    !hex ||
    mediaType !== 'application/json' ||
    !Number.isSafeInteger(bytes) ||
    bytes <= 0 ||
    bytes > 64 * 1024 * 1024
  )
    throw Error('Bad meta descriptor');
  const path = join(dir, '..', '..', 'blobs', 'sha256', hex.slice(0, 2), hex);
  const stat = statSync(path);
  if (!stat.isFile() || stat.size !== bytes) throw Error('Bad meta size');
  const body = readFileSync(path);
  if (body.length !== bytes || createHash('sha256').update(body).digest('hex') !== hex) throw Error('Bad meta content');
  const value = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(body));
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw Error('Bad header slot');
  return value;
}

async function readSession(dir, since, before) {
  const parts = logParts(dir);
  const events = [];
  let next,
    previous = -1;
  for (const part of parts) {
    const number = Number(part.slice(4));
    const separate = number !== previous + 1;
    if (separate && (previous < 0 || number !== previous + 2)) throw Error('Missing log');
    previous = number;
    const path = join(dir, part);
    const size = statSync(path).size;
    let remaining = 0,
      groupEnd = 0,
      bytes = 0;
    const lines = createInterface({ input: createReadStream(path), crlfDelay: Infinity });
    for await (const line of lines) {
      const payload = line.slice(44);
      if (
        !/^[\da-f]{16} (?:[\da-f]{8} ){3}/.test(line) ||
        Number.parseInt(line.slice(17, 25), 16) !== Buffer.byteLength(payload)
      )
        throw Error('Frame');
      const ordinal = Number.parseInt(line.slice(0, 16), 16);
      const head = separate && bytes === 0;
      bytes += Buffer.byteLength(line) + 1;
      if (head || payload.startsWith('#')) {
        // Inline markers share their first member's ordinal. A large group follows a file
        // number gap and carries a checkpoint with its own ordinal (mixdog-store frame_batch).
        const marker = /^#(group|gfile) ([a-f0-9]{8}) ([a-f0-9]{16}) [a-f0-9]{64}(?: (.+))?$/.exec(payload);
        if (remaining || !marker || ordinal !== next || head !== (marker[1] === 'gfile')) throw Error('Bad group');
        remaining = Number.parseInt(marker[2], 16);
        groupEnd = bytes + Number.parseInt(marker[3], 16);
        if (remaining < 2 || groupEnd > size) throw Error('Incomplete group');
        if (head) {
          if (groupEnd !== size || JSON.parse(marker[4]).k !== 'checkpoint') throw Error('Bad group file');
          next++;
        } else if (marker[4]) throw Error('Bad marker');
        continue;
      }
      const event = JSON.parse(payload);
      if (!events.length) next = event.base?.end_ordinal_exclusive ?? 0;
      if (!Number.isSafeInteger(next) || ordinal !== next) throw Error('Ordinal');
      next++;
      if (remaining && --remaining === 0 && bytes !== groupEnd) throw Error('Group size');
      events.push(event);
    }
    if (!size || remaining || bytes !== size || statSync(path).size !== size) throw Error('Incomplete log');
  }
  if (logParts(dir).join() !== parts.join()) throw Error('Rotated log');
  if (!events.length || !events.some((e) => e.k === 'run' && e.phase === 'started' && e.at >= since && e.at < before))
    return [];
  if (events[0].k !== 'session') throw Error('Missing header');
  if (!events[0].header?.inline) events[0].header = { inline: readHeaderBlob(dir, events[0].header?.blob) };
  if (events.some((e) => e.k === 'item' && e.form === 'message' && !e.body?.inline)) throw Error('External message');
  for (const e of events) {
    if (e.k !== 'meta' || e.change?.inline) continue;
    const change = readHeaderBlob(dir, e.change?.blob);
    if (!change.set || typeof change.set !== 'object' || Array.isArray(change.set) || !Array.isArray(change.unset))
      throw Error('Bad meta change');
    e.change = { inline: change };
  }
  return events;
}

export async function measureLogs(root, since, before, strict = false, options) {
  const report = sample(options);
  for (const d of readdirSync(root, { withFileTypes: true })) {
    if (!d.isDirectory()) continue;
    let events;
    try {
      events = await readSession(join(root, d.name), since, before);
    } catch {
      if (strict) throw Error('Session unreadable, incomplete or changed during sampling');
      report.unavailable++;
      continue;
    }
    if (!events.length) continue;
    measureSession(report, events, since, before);
  }
  return report;
}
